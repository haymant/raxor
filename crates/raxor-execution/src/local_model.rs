//! DEPRECATED: local-model (GGUF) load-time preflight
//! (WORKFLOW-ADR §10 R4).
//!
//! LI decision (direct LLM executor): RAXOR does not embed GGUF /
//! llama.cpp and does not fit local models itself. Local models run
//! in standalone OpenAI-compatible servers (oMLX, MLX-LM, Ollama,
//! LM Studio) reached over HTTP — see docs/LLM-PROVIDERS.md. The
//! `POST /api/v1/local-model/preflight` endpoint is removed; this
//! module is retained only as deprecated, unreferenced decision
//! logic and must not gain new callers.
//!
//! Adapted from RIGA `crates/riga-server/src/local_model.rs` at
//! baseline `7f0bc6e` (MIT, Copyright (c) 2026 Haymant): the
//! per-device safety margin (`FIT_MARGIN_BYTES`, 1.5 GiB — room for
//! the llama.cpp compute buffer, driver pools, and another process
//! taking VRAM between fit and load), context resolution
//! (`MIN_CONTEXT`/`MAX_CONTEXT`/`DEFAULT_CONTEXT`,
//! `requested_context`, `resolve_context`), and the CPU-fallback
//! behavior when no GPU plan fits free device memory. Changes for
//! RAXOR: this is a pure preflight decision over caller-supplied
//! measurements (no llama.cpp FFI, no download, no engine), the
//! margin is configurable, and unknown free memory / KV size yields
//! an explicit unknown decision — never a claimed fit. It is a
//! load-time admission input, not per-task GPU telemetry: a fitted
//! plan does not claim per-task GPU use (§10 R4 exit criteria).

use serde::{Deserialize, Serialize};

pub const MIN_CONTEXT: u32 = 1024;
pub const MAX_CONTEXT: u32 = 131_072;
pub const DEFAULT_CONTEXT: u32 = 16_384;
/// RIGA `FIT_MARGIN_BYTES`: device memory the auto-fit planner is
/// told to leave unused, per device.
pub const DEFAULT_FIT_MARGIN_BYTES: u64 = 1536 * 1024 * 1024;

/// Parse a context override into a positive token count; absent,
/// junk, or zero returns `None` (RIGA `parse_context_override`).
pub fn parse_context_override(value: Option<&str>) -> Option<u32> {
    value
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|value| *value > 0)
}

/// The fallback context window: curated window capped at
/// `DEFAULT_CONTEXT`, override wins (RIGA `requested_context`).
pub fn requested_context(curated_max: Option<u32>, override_value: Option<&str>) -> u32 {
    parse_context_override(override_value)
        .unwrap_or_else(|| curated_max.unwrap_or(DEFAULT_CONTEXT).min(DEFAULT_CONTEXT))
}

/// Clamp a wanted window to the trained window (RIGA
/// `resolve_context`); a zero/unknown trained window cannot make
/// the clamp panic.
pub fn resolve_context(trained: u32, wanted: u32) -> u32 {
    let ceiling = trained.clamp(MIN_CONTEXT, u32::MAX).min(MAX_CONTEXT);
    wanted.clamp(MIN_CONTEXT, ceiling)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalModelPreflightRequest {
    pub model_name: String,
    /// GGUF weights size on disk / in memory.
    pub model_bytes: u64,
    /// Total transformer layers, when known (for partial offload).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_layers: Option<u32>,
    /// KV-cache bytes per context token, when the backend can
    /// report it. `None` = unknown, fit cannot be claimed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kv_bytes_per_token: Option<u64>,
    pub trained_context: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curated_max_context: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_override: Option<String>,
    /// Measured free VRAM; `None` = sensor unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_vram_bytes: Option<u64>,
    /// Measured free system RAM; `None` = sensor unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_ram_bytes: Option<u64>,
    /// Safety margin left unused per device (configurable;
    /// default RIGA 1.5 GiB).
    #[serde(default = "default_margin")]
    pub safety_margin_bytes: u64,
    #[serde(default = "default_true")]
    pub allow_cpu_fallback: bool,
}

fn default_margin() -> u64 {
    DEFAULT_FIT_MARGIN_BYTES
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalModelFit {
    /// Whole model + KV + margin fits free VRAM.
    GpuFull,
    /// Some layers offload; the rest stay on CPU.
    GpuPartial,
    /// No GPU plan fits; load on CPU (RIGA fallback).
    CpuFallback,
    /// Does not fit anywhere measured.
    Reject,
    /// Free memory or KV size unknown: no fit is claimed; a user
    /// decision (or a real backend fit) is required.
    UnknownRequireDecision,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalModelPreflight {
    pub fit: LocalModelFit,
    pub resolved_context: u32,
    /// Layers to offload when known (`None` = backend decides /
    /// unknown; never a fabricated count).
    pub gpu_layers: Option<u32>,
    pub estimated_device_bytes: Option<u64>,
    pub safety_margin_bytes: u64,
    pub reasons: Vec<String>,
    /// Explicitly false: preflight is not per-task GPU telemetry.
    pub claims_per_task_gpu_use: bool,
}

/// Pure preflight mirroring RIGA's fit-or-CPU-fallback behavior
/// over measured inputs.
pub fn preflight(request: &LocalModelPreflightRequest) -> LocalModelPreflight {
    let wanted = requested_context(
        request.curated_max_context,
        request.context_override.as_deref(),
    )
    .clamp(MIN_CONTEXT, MAX_CONTEXT);
    let resolved_context = resolve_context(request.trained_context, wanted);
    let margin = request.safety_margin_bytes;
    let mut reasons = Vec::new();

    let kv_bytes = request
        .kv_bytes_per_token
        .map(|per_token| per_token.saturating_mul(u64::from(resolved_context)));
    let estimated = kv_bytes.map(|kv| request.model_bytes.saturating_add(kv));

    let make = |fit, gpu_layers, reasons| LocalModelPreflight {
        fit,
        resolved_context,
        gpu_layers,
        estimated_device_bytes: estimated,
        safety_margin_bytes: margin,
        reasons,
        claims_per_task_gpu_use: false,
    };

    let (Some(estimated_bytes), Some(free_vram)) = (estimated, request.free_vram_bytes) else {
        if estimated.is_none() {
            reasons.push(
                "KV-cache size unknown (kv_bytes_per_token not reported); \
                 GPU fit cannot be claimed"
                    .to_string(),
            );
        }
        if request.free_vram_bytes.is_none() {
            reasons.push("free VRAM unknown (no GPU sensor); fit cannot be claimed".into());
        }
        // CPU fallback only when RAM is measured and sufficient.
        if request.allow_cpu_fallback {
            if let (Some(est), Some(free_ram)) = (estimated, request.free_ram_bytes) {
                if est.saturating_add(margin) <= free_ram {
                    reasons.push("measured free RAM fits model + KV + margin; CPU fallback".into());
                    return make(LocalModelFit::CpuFallback, Some(0), reasons);
                }
            }
        }
        return make(LocalModelFit::UnknownRequireDecision, None, reasons);
    };

    let needed = estimated_bytes.saturating_add(margin);
    if needed <= free_vram {
        reasons.push(format!(
            "model + KV ({estimated_bytes} B) + margin ({margin} B) fits free VRAM ({free_vram} B)"
        ));
        return make(LocalModelFit::GpuFull, request.total_layers, reasons);
    }

    // Partial offload: KV + margin first, remaining VRAM holds a
    // fraction of the weights (uniform-layer approximation, the
    // same shape as llama.cpp fit_params reducing GPU layers).
    let kv = kv_bytes.unwrap_or(0);
    let usable_for_weights = free_vram.saturating_sub(kv).saturating_sub(margin);
    if usable_for_weights > 0 && request.model_bytes > 0 {
        if let Some(total_layers) = request.total_layers.filter(|n| *n > 0) {
            let layers = ((usable_for_weights as u128 * u128::from(total_layers))
                / u128::from(request.model_bytes)) as u32;
            if layers > 0 && layers < total_layers {
                reasons.push(format!(
                    "full model + KV + margin ({needed} B) exceeds free VRAM \
                     ({free_vram} B); offloading {layers}/{total_layers} layers"
                ));
                return make(LocalModelFit::GpuPartial, Some(layers), reasons);
            }
        } else {
            reasons.push(
                "partial offload possible but layer count unknown; backend fit decides".into(),
            );
            return make(LocalModelFit::GpuPartial, None, reasons);
        }
    }

    if request.allow_cpu_fallback {
        match request.free_ram_bytes {
            Some(free_ram) if needed <= free_ram => {
                reasons
                    .push("no GPU plan fits free VRAM; loading on CPU (measured RAM fits)".into());
                return make(LocalModelFit::CpuFallback, Some(0), reasons);
            }
            Some(free_ram) => {
                reasons.push(format!(
                    "model + KV + margin ({needed} B) exceeds free VRAM ({free_vram} B) \
                     and free RAM ({free_ram} B)"
                ));
                return make(LocalModelFit::Reject, Some(0), reasons);
            }
            None => {
                reasons.push(
                    "no GPU plan fits and free RAM is unknown; CPU fallback not claimed".into(),
                );
                return make(LocalModelFit::UnknownRequireDecision, None, reasons);
            }
        }
    }
    reasons.push(format!(
        "model + KV + margin ({needed} B) exceeds free VRAM ({free_vram} B) \
         and CPU fallback is disabled"
    ));
    make(LocalModelFit::Reject, Some(0), reasons)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> LocalModelPreflightRequest {
        LocalModelPreflightRequest {
            model_name: "qwen3-4b".into(),
            model_bytes: 2_500_000_000,
            total_layers: Some(36),
            kv_bytes_per_token: Some(100_000),
            trained_context: 32_768,
            curated_max_context: Some(32_768),
            context_override: None,
            free_vram_bytes: Some(8_000_000_000),
            free_ram_bytes: Some(16_000_000_000),
            safety_margin_bytes: DEFAULT_FIT_MARGIN_BYTES,
            allow_cpu_fallback: true,
        }
    }

    #[test]
    fn context_resolution_matches_riga_semantics() {
        assert_eq!(requested_context(Some(131_072), None), DEFAULT_CONTEXT);
        assert_eq!(requested_context(None, Some("32768")), 32_768);
        assert_eq!(requested_context(None, Some("junk")), DEFAULT_CONTEXT);
        assert_eq!(requested_context(None, Some("0")), DEFAULT_CONTEXT);
        assert_eq!(resolve_context(32_768, 131_072), 32_768);
        assert_eq!(resolve_context(0, 16_384), MIN_CONTEXT);
        assert_eq!(resolve_context(1_000_000, 1_000_000), MAX_CONTEXT);
    }

    #[test]
    fn full_gpu_fit_includes_safety_margin() {
        let result = preflight(&request());
        assert_eq!(result.fit, LocalModelFit::GpuFull);
        assert_eq!(result.gpu_layers, Some(36));
        assert_eq!(result.resolved_context, DEFAULT_CONTEXT);
        assert!(!result.claims_per_task_gpu_use);
        // Shrink free VRAM below model+KV+margin: no longer full.
        let mut tight = request();
        tight.free_vram_bytes = Some(4_000_000_000);
        assert_ne!(preflight(&tight).fit, LocalModelFit::GpuFull);
    }

    #[test]
    fn partial_offload_reduces_layers() {
        let mut req = request();
        // KV = 16384*100k = 1.6384GB; margin 1.61GB; free 4.5GB
        // leaves ~1.25GB for weights of 2.5GB -> ~18/36 layers.
        req.free_vram_bytes = Some(4_500_000_000);
        let result = preflight(&req);
        assert_eq!(result.fit, LocalModelFit::GpuPartial);
        let layers = result.gpu_layers.unwrap();
        assert!(layers > 0 && layers < 36, "layers={layers}");
    }

    #[test]
    fn cpu_fallback_and_reject() {
        let mut req = request();
        req.free_vram_bytes = Some(1_000_000_000);
        assert_eq!(preflight(&req).fit, LocalModelFit::CpuFallback);
        assert_eq!(preflight(&req).gpu_layers, Some(0));
        req.free_ram_bytes = Some(1_000_000_000);
        assert_eq!(preflight(&req).fit, LocalModelFit::Reject);
        req.allow_cpu_fallback = false;
        req.free_ram_bytes = Some(64_000_000_000);
        assert_eq!(preflight(&req).fit, LocalModelFit::Reject);
    }

    #[test]
    fn unknown_sensors_claim_no_fit() {
        let mut req = request();
        req.free_vram_bytes = None;
        req.free_ram_bytes = None;
        assert_eq!(preflight(&req).fit, LocalModelFit::UnknownRequireDecision);
        let mut req = request();
        req.kv_bytes_per_token = None;
        let result = preflight(&req);
        assert_eq!(result.fit, LocalModelFit::UnknownRequireDecision);
        assert_eq!(result.estimated_device_bytes, None);
        assert_eq!(result.gpu_layers, None);
    }

    #[test]
    fn margin_is_configurable() {
        let mut req = request();
        req.free_vram_bytes = Some(4_500_000_000);
        assert_eq!(preflight(&req).fit, LocalModelFit::GpuPartial);
        req.safety_margin_bytes = 0;
        // model 2.5GB + KV 1.6384GB = 4.1384GB <= 4.5GB free.
        assert_eq!(preflight(&req).fit, LocalModelFit::GpuFull);
    }
}
