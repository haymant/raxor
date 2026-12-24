//! RAXOR protocol types: ACP (official SDK pin) + AG-UI wire shapes.
pub use agent_client_protocol as acp;

/// ACP stable protocol version RAXOR speaks in production.
pub const ACP_PROTOCOL_VERSION: u16 = 1;
/// Exact ACP Rust SDK pin (see docs/DECISIONS.md).
pub const ACP_SDK_VERSION: &str = "5.10.0";

/// E9 v2 preview schema types (SDK `unstable_protocol_v2`), exposed
/// only under the `acp-v2-preview` cargo feature for compile-checking
/// against the official schema. Not wired into the bridge: no v2
/// wire is spoken until a v2 bridge lands behind negotiation.
#[cfg(feature = "acp-v2-preview")]
pub use acp::v2::schema as acp_v2_schema;

#[cfg(test)]
mod tests {
    #[test]
    fn sdk_types_resolve() {
        // Official generated types must resolve; we never invent ACP wire types.
        let v = serde_json::to_value(crate::acp::schema::ProtocolVersion::V1).unwrap();
        assert_eq!(v, serde_json::json!(1));
    }
}

/// AG-UI run input (subset RAXOR consumes; official shape per AG-UI 1.0).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunAgentInput {
    pub thread_id: String,
    pub run_id: String,
    #[serde(default)]
    pub messages: Vec<serde_json::Value>,
    #[serde(default)]
    pub state: serde_json::Value,
    #[serde(default)]
    pub tools: Vec<serde_json::Value>,
    #[serde(default)]
    pub context: Vec<serde_json::Value>,
    #[serde(default)]
    pub forwarded_props: serde_json::Value,
    #[serde(default)]
    pub resume: Vec<serde_json::Value>,
}

/// JSON-RPC 2.0 batch arrays are rejected with -32600 (ADR §4).
pub fn reject_batch(msg: &serde_json::Value) -> Option<serde_json::Value> {
    if msg.is_array() {
        Some(serde_json::json!({"jsonrpc":"2.0","id":null,
            "error":{"code":-32600,"message":"batch requests not supported"}}))
    } else {
        None
    }
}

#[cfg(test)]
mod agui_tests {
    #[test]
    fn batch_rejected() {
        let r = super::reject_batch(&serde_json::json!([{"jsonrpc":"2.0"}])).unwrap();
        assert_eq!(r["error"]["code"], -32600);
        assert!(super::reject_batch(&serde_json::json!({"jsonrpc":"2.0"})).is_none());
    }
    #[test]
    fn run_input_parses() {
        let v: super::RunAgentInput = serde_json::from_value(serde_json::json!({
            "threadId":"t","runId":"r","messages":[]}))
        .unwrap();
        assert_eq!(v.thread_id, "t");
    }
}
