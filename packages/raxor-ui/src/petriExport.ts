/**
 * Self-contained Petri/DAG diagram export (LI request 2026-12-24):
 * the exported JSON renders the same visuals after the original
 * conversation is deleted — net graph + marking, view state, node
 * positions, and the embedded history items that detail/scroll-
 * highlight resolve against. No server, conversation, or credential
 * is needed (credential-shaped fields are stripped on export).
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

const SECRET_KEY =
  /^(api[_-]?key|authorization|password|passwd|secret|access[_-]?token|refresh[_-]?token|bearer|cookie)$/i;

/** Deep-clone dropping credential-shaped fields at any depth. */
export function stripSecrets(value: any): any {
  if (Array.isArray(value)) return value.map(stripSecrets);
  if (value && typeof value === "object") {
    const out: Record<string, any> = {};
    for (const [k, v] of Object.entries(value)) {
      if (!SECRET_KEY.test(k)) out[k] = stripSecrets(v);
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
