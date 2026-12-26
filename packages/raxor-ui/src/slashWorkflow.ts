/**
 * `/r` slash-workflow composer helpers (RSI R1,
 * docs/SLASH-WORKFLOWS.md). Pure functions over the
 * `/workflow-templates` list shape; the server parser
 * (`crates/raxor-server/src/slash_workflow.rs`) is the source of
 * truth for syntax — these only build menu entries and the
 * inserted template text. Selecting an entry inserts text into
 * the composer; it never sends.
 */

export interface SlashWorkflowParam {
  name: string;
  type: string;
  required?: boolean;
  default?: unknown;
  description?: string;
}

export interface SlashWorkflowTemplate {
  id: string;
  name: string;
  description?: string | null;
  /** `"system"` for seeded templates; anything else is the
   *  caller's own. */
  owner_id?: string | null;
  /** Archived templates never appear in the `/r` menu. */
  archived_at?: string | null;
  latest_published_revision?: {
    id: string;
    revision: number;
    definition_json?: { params?: SlashWorkflowParam[] } | null;
  } | null;
}

/** Templates that can actually run via `/r`: latest published
 *  revision present, not archived. When the caller owns a copy of
 *  a system template under the same name, only theirs is listed —
 *  `/r` resolution prefers the owner's, so showing both would be
 *  two identical entries for one resolution. Sorted by name for a
 *  stable menu. */
export function publishedSlashWorkflows(
  items: SlashWorkflowTemplate[],
): SlashWorkflowTemplate[] {
  const runnable = items.filter(
    (t) => t?.name && t.latest_published_revision && !t.archived_at);
  const ownedNames = new Set(
    runnable.filter((t) => t.owner_id !== "system").map((t) => t.name));
  return runnable
    .filter((t) => t.owner_id !== "system" || !ownedNames.has(t.name))
    .slice()
    .sort((a, b) => a.name.localeCompare(b.name));
}

export function slashWorkflowParams(
  t: SlashWorkflowTemplate,
): SlashWorkflowParam[] {
  let definition: any = t.latest_published_revision?.definition_json;
  if (typeof definition === "string") {
    try { definition = JSON.parse(definition); } catch { return []; }
  }
  const params = definition?.params;
  return Array.isArray(params) ? params : [];
}

/** Menu label; the popover renders `/{label}`, so this shows as
 *  `/r[Name]` and matches queries for `r`, the name, or params. */
export function slashWorkflowLabel(t: SlashWorkflowTemplate): string {
  return `r[${t.name}]`;
}

function paramHint(p: SlashWorkflowParam): string {
  const bits = [p.type];
  if (p.required && p.default === undefined) bits.push("required");
  else if (p.default !== undefined) {
    bits.push(`default ${JSON.stringify(p.default)}`);
  }
  return `${p.name} (${bits.join(", ")})`;
}

/** Menu description: revision + parameter hint. */
export function slashWorkflowDescription(
  t: SlashWorkflowTemplate,
): string {
  const rev = t.latest_published_revision?.revision;
  const params = slashWorkflowParams(t);
  const ownerTag = t.owner_id === "system" ? " · system"
    : t.owner_id ? " · yours" : "";
  const head = `workflow${rev !== undefined ? ` rev ${rev}` : ""}${ownerTag}`;
  if (!params.length) return `${head} · no parameters`;
  return `${head} · params: ${params.map(paramHint).join(", ")}`;
}

function escapeBracketName(name: string): string {
  return name.replace(/\\/g, "\\\\").replace(/\]/g, "\\]");
}

/**
 * Text inserted when a workflow entry is selected:
 * `/r[Name](required=, other=) ` with placeholders for required
 * parameters that have no default. Parameters with defaults are
 * omitted (the server applies them), and a required string
 * `prompt` parameter is omitted because the free text after the
 * invocation binds to it. A required secret_ref gets the JSON
 * reference form as its placeholder — never a plaintext slot.
 */
export function slashWorkflowInsertText(
  t: SlashWorkflowTemplate,
): string {
  const placeholders = slashWorkflowParams(t)
    .filter(
      (p) =>
        p.required &&
        p.default === undefined &&
        !(p.name === "prompt" && p.type === "string"),
    )
    .map((p) =>
      p.type === "secret_ref"
        ? `${p.name}={"secret_ref":""}`
        : `${p.name}=`,
    );
  const base = `/r[${escapeBracketName(t.name)}]`;
  return placeholders.length
    ? `${base}(${placeholders.join(", ")}) `
    : `${base} `;
}

/** The generic `/r` entry: syntax discoverability. */
export const SLASH_WORKFLOW_ENTRY = {
  id: "r",
  label: "r",
  description:
    "Run a workflow: /r[workflow name](param=value) free text prompt",
  insertText: "/r[] ",
};
