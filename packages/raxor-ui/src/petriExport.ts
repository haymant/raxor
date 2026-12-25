/**
 * Self-contained Petri/DAG diagram export (LI request 2026-12-24):
 * the exported JSON renders the same visuals after the original
 * conversation is deleted — net graph + marking, view state, node
 * positions, and the embedded history items that detail/scroll-
 * highlight resolve against. No server or conversation is needed.
 * Credential-shaped fields are dropped and credential values in
 * embedded text are redacted best-effort on export, but the file
 * still contains the full conversation history — treat it as
 * private, not as a share-safe artefact.
 */
export const PETRI_EXPORT_SCHEMA = "raxor.petri-export/v1";

export interface PetriExportView {
  mode: "petri" | "dag";
  granularity: "run" | "tool";
  density: "concise" | "detailed";
  promptSelection: string;
}

export interface PetriExport {
  schema: typeof PETRI_EXPORT_SCHEMA;
  exportedAt: string;
  title: string;
  meta?: string;
  view: PetriExportView;
  /** Net graph: places/transitions/arcs (+ detail annotations). */
  net: any;
  /** Marking: tokens with placeKey/state/payload/timestamps. */
  tokens: any[];
  enabled: string[];
  /** Effective node positions (auto-layout + dragged overrides),
   *  keyed by xyflow node id (`p:<place>` / `t:<transition>`). */
  positions: Record<string, { x: number; y: number }>;
  /** Embedded linear history for detail equivalence. */
  history: { messages: any[]; parts: any[]; approvals: any[];
    subagents?: any[] };
  projection?: Record<string, any>;
}

/** Split a field name into word segments across camelCase,
 * snake_case, kebab-case and dotted forms, so `client_secret`,
 * `x-api-key`, `authToken` and `set-cookie` are recognised — the
 * previous exact-name match missed all of those. Segment-aware, so
 * the Petri `tokens` array, `tokenCount` metrics and `publicKey`
 * survive. */
function keySegments(key: string): string[] {
  return key
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1 $2")
    .split(/[^A-Za-z0-9]+/)
    .filter(Boolean)
    .map((w) => w.toLowerCase());
}

function isSecretKey(key: string): boolean {
  const seg = keySegments(key);
  const joined = seg.join("");
  if (["apikey", "privatekey", "clientsecret", "setcookie",
    "authorization", "password", "passwd", "secret", "bearer",
    "cookie", "credential", "credentials"].includes(joined)) return true;
  const has = (w: string) => seg.includes(w);
  const adjacent = (a: string, b: string) =>
    seg.some((w, i) => w === a && seg[i + 1] === b);
  if (has("password") || has("passwd") || has("secret")
    || has("credential") || has("credentials")
    || has("authorization") || has("cookie") || has("bearer")) return true;
  if (adjacent("api", "key") || adjacent("private", "key")
    || adjacent("signing", "key") || adjacent("encryption", "key")) return true;
  // A trailing `token` segment is a credential (auth_token,
  // accessToken, token); a leading one is usually a metric
  // (tokenCount, tokenUsage) and `tokens` is the Petri marking.
  if (seg[seg.length - 1] === "token") return true;
  return false;
}

const REDACTED = "[REDACTED]";

/** Redact credential values embedded in free text. The embedded
 * history carries full tool results, so a secret can arrive inside
 * a string (env dump, curl header, URL) with no field name at all.
 * Best-effort by design: explicit headers/assignments, PEM blocks,
 * URL userinfo, JWTs and well-known token prefixes. It is not a
 * guarantee that an export is safe to share. */
export function redactSecretsInString(text: string): string {
  return text
    .replace(/-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----/g,
      REDACTED)
    .replace(/(authorization\s*[:=]\s*(?:bearer|basic|token)?\s*)[^\s"',}]+/gi,
      `$1${REDACTED}`)
    .replace(/\b(bearer|basic)\s+[A-Za-z0-9._~+\/-]{8,}={0,2}/gi,
      `$1 ${REDACTED}`)
    .replace(/([A-Za-z0-9_.-]*(?:api[_-]?key|client[_-]?secret|secret|password|passwd|access[_-]?token|refresh[_-]?token|auth[_-]?token|private[_-]?key)[A-Za-z0-9_.-]*"?\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,;}]+)/gi,
      `$1${REDACTED}`)
    .replace(/([a-z][a-z0-9+.-]*:\/\/)[^\/\s@]+@/gi, `$1${REDACTED}@`)
    .replace(/\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b/g,
      REDACTED)
    .replace(/\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b/g, REDACTED)
    .replace(/\bgithub_pat_[A-Za-z0-9_]{20,}\b/g, REDACTED)
    .replace(/\bsk-(?:proj-)?[A-Za-z0-9_-]{20,}\b/g, REDACTED)
    .replace(/\bAKIA[0-9A-Z]{16}\b/g, REDACTED)
    .replace(/\bxox[baprs]-[A-Za-z0-9-]{10,}\b/g, REDACTED)
    .replace(/\bAIza[A-Za-z0-9_-]{20,}\b/g, REDACTED)
    .replace(/\bnpm_[A-Za-z0-9]{20,}\b/g, REDACTED);
}

/** Deep-clone dropping credential-shaped fields at any depth and
 * redacting credential values embedded in strings. */
export function stripSecrets(value: any): any {
  if (typeof value === "string") return redactSecretsInString(value);
  if (Array.isArray(value)) return value.map(stripSecrets);
  if (value && typeof value === "object") {
    const out: Record<string, any> = {};
    for (const [k, v] of Object.entries(value)) {
      if (!isSecretKey(k)) out[k] = stripSecrets(v);
    }
    return out;
  }
  return value;
}

export function buildPetriExport(input: Omit<PetriExport, "schema" | "exportedAt">
  & { exportedAt?: string }): PetriExport {
  return stripSecrets({
    schema: PETRI_EXPORT_SCHEMA,
    exportedAt: input.exportedAt ?? new Date().toISOString(),
    title: input.title || "RAXOR Petri net",
    meta: input.meta,
    view: input.view,
    net: input.net,
    tokens: input.tokens ?? [],
    enabled: input.enabled ?? [],
    positions: input.positions ?? {},
    history: {
      messages: input.history?.messages ?? [],
      parts: input.history?.parts ?? [],
      approvals: input.history?.approvals ?? [],
      subagents: input.history?.subagents ?? [],
    },
    projection: input.projection,
  });
}

export function serializePetriExport(exp: PetriExport): string {
  return JSON.stringify(exp, null, 2);
}

export type PetriImportResult =
  | { ok: true; value: PetriExport }
  | { ok: false; error: string };

const isObj = (v: any) => !!v && typeof v === "object" && !Array.isArray(v);
const strArr = (v: any): string[] =>
  Array.isArray(v) ? v.filter((x) => typeof x === "string") : [];

/** Validate an imported file. Errors are human-readable; unknown
 *  extra fields are ignored so newer exports degrade gracefully
 *  within v1, but a different schema/version is rejected. */
export function parsePetriExport(text: string): PetriImportResult {
  let raw: any;
  try {
    raw = JSON.parse(text);
  } catch (e) {
    return { ok: false,
      error: `Not valid JSON (${e instanceof Error ? e.message : "parse error"}). `
        + "Choose a file exported from the Workflow diagram." };
  }
  if (!isObj(raw)) {
    return { ok: false, error: "Export file must contain a JSON object." };
  }
  if (raw.schema !== PETRI_EXPORT_SCHEMA) {
    return { ok: false,
      error: `Unsupported schema ${JSON.stringify(raw.schema ?? null)} — `
        + `expected "${PETRI_EXPORT_SCHEMA}".` };
  }
  const net = raw.net;
  if (!isObj(net) || !Array.isArray(net.places)
    || !Array.isArray(net.transitions)) {
    return { ok: false,
      error: "Export is missing its net graph (net.places / net.transitions)." };
  }
  for (const [kind, list] of [["place", net.places],
    ["transition", net.transitions]] as const) {
    for (const item of list) {
      if (!isObj(item) || typeof item.id !== "string" || !item.id
        || typeof item.name !== "string") {
        return { ok: false,
          error: `Net ${kind} is missing a string id/name.` };
      }
    }
  }
  const ids = new Set([...net.places, ...net.transitions].map((x: any) => x.id));
  if (net.arcs != null && !Array.isArray(net.arcs)) {
    return { ok: false, error: "net.arcs must be an array when present." };
  }
  for (const arc of net.arcs ?? []) {
    if (!isObj(arc) || !ids.has(arc.from) || !ids.has(arc.to)) {
      return { ok: false,
        error: `Arc references unknown place/transition `
          + `(${JSON.stringify(arc?.from)} → ${JSON.stringify(arc?.to)}).` };
    }
  }
  const positions: PetriExport["positions"] = {};
  if (raw.positions != null) {
    if (!isObj(raw.positions)) {
      return { ok: false, error: "positions must be an object of {x, y}." };
    }
    for (const [id, pos] of Object.entries(
      raw.positions as Record<string, any>)) {
      if (!isObj(pos) || !Number.isFinite(pos.x)
        || !Number.isFinite(pos.y)) {
        return { ok: false,
          error: `Position for node "${id}" is not finite {x, y}.` };
      }
      positions[id] = { x: pos.x, y: pos.y };
    }
  }
  const viewRaw = isObj(raw.view) ? raw.view : {};
  const view: PetriExportView = {
    mode: viewRaw.mode === "dag" ? "dag" : "petri",
    granularity: viewRaw.granularity === "tool" ? "tool" : "run",
    density: viewRaw.density === "detailed" ? "detailed" : "concise",
    promptSelection: typeof viewRaw.promptSelection === "string"
      ? viewRaw.promptSelection : "latest",
  };
  const historyRaw = isObj(raw.history) ? raw.history : {};
  return {
    ok: true,
    value: stripSecrets({
      schema: PETRI_EXPORT_SCHEMA,
      exportedAt: typeof raw.exportedAt === "string"
        ? raw.exportedAt : new Date(0).toISOString(),
      title: typeof raw.title === "string" && raw.title
        ? raw.title : "Imported Petri net",
      meta: typeof raw.meta === "string" ? raw.meta : undefined,
      view,
      net,
      tokens: Array.isArray(raw.tokens) ? raw.tokens : [],
      enabled: strArr(raw.enabled),
      positions,
      history: {
        messages: Array.isArray(historyRaw.messages)
          ? historyRaw.messages : [],
        parts: Array.isArray(historyRaw.parts) ? historyRaw.parts : [],
        approvals: Array.isArray(historyRaw.approvals)
          ? historyRaw.approvals : [],
        subagents: Array.isArray(historyRaw.subagents)
          ? historyRaw.subagents : [],
      },
      projection: isObj(raw.projection) ? raw.projection : undefined,
    }),
  };
}
