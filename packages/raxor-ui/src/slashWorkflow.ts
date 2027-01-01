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

/**
 * Resolved-params preview (explicit > prompt-inferred > default).
 * Mirror of the authoritative Rust inference in
 * crates/raxor-server/src/slash_workflow.rs (resolve_params) and
 * raxor-nip-handlers resolve_params: deterministic only, fills only
 * declared well-known fields, every value labelled by source. The
 * composer renders this before send; the server re-resolves on send.
 */
const INFERRED_FIELDS = new Set([
  "topics", "sectors", "period", "period_days", "source_types",
  "length_minutes", "length_min_minutes", "length_max_minutes",
  "audience", "tone", "publish",
]);

function periodLabel(days: number): string {
  return days === 1 ? "1 day" : days === 2 ? "2 days"
    : days === 7 ? "1 week" : days === 30 ? "1 month"
    : days % 30 === 0 ? `${days / 30} months`
    : days % 7 === 0 ? `${days / 7} weeks` : `${days} days`;
}

export function inferPromptParams(
  prompt: string,
): Record<string, unknown> {
  const low = ` ${prompt.replace(/\s+/g, " ").trim().toLowerCase()} `;
  const has = (p: string) =>
    new RegExp(`(?<![a-z0-9])${p.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}(?![a-z0-9])`)
      .test(low);
  const out: Record<string, unknown> = {};
  const pm = low.match(
    /\b(?:past|last|previous|recent)\s+(\d+)\s*(days?|weeks?|months?)\b/);
  let days: number | null = null;
  if (pm) {
    days = Number(pm[1]) *
      (pm[2].startsWith("d") ? 1 : pm[2].startsWith("w") ? 7 : 30);
  } else if (has("today") || has("yesterday")) days = 1;
  else if (has("this week")) days = 7;
  else if (has("this month")) days = 30;
  if (days) {
    out.period_days = days;
    out.period = periodLabel(days);
  }
  const found: [number, string][] = [];
  for (const [phrases, name] of [
    [["youtube", "you tube", "yt"], "youtube"],
    [["news", "articles", "article", "headlines", "headline"], "news"],
    [["podcasts", "podcast"], "podcast"],
  ] as [string[], string][]) {
    const idx = phrases.map((p) => low.indexOf(p)).filter((i) => i >= 0);
    if (idx.length && phrases.some(has)) found.push([Math.min(...idx), name]);
  }
  if (found.length) {
    out.source_types = found.sort((a, b) => a[0] - b[0]).map(([, n]) => n);
  }
  const range = low.match(/\b(\d+(?:\.\d+)?)-(\d+(?:\.\d+)?)\s*(?:minutes?|mins?)\b/);
  if (range && Number(range[1]) >= 0.5 && Number(range[1]) < Number(range[2])
      && Number(range[2]) <= 120) {
    out.length_min_minutes = Number(range[1]);
    out.length_max_minutes = Number(range[2]);
    out.length_minutes = (Number(range[1]) + Number(range[2])) / 2;
  } else {
    const single = low.match(/\b(\d+(?:\.\d+)?)\s*(?:minutes?|mins?)\b/);
    if (single && Number(single[1]) >= 0.5 && Number(single[1]) <= 120) {
      out.length_minutes = Number(single[1]);
    }
  }
  const yt = has("youtube") || has("you tube");
  const wc = has("wechat") || has("weixin");
  if (yt && wc) out.audience = "youtube-wechat";
  else if (has("for beginners") || has("beginner")) out.audience = "beginners";
  else if (has("for investors")) out.audience = "investors";
  else if (has("general audience")) out.audience = "general";
  else if (wc) out.audience = "wechat";
  else if (yt && ["for youtube", "on youtube", "youtube only",
    "youtube audience", "youtube video"].some(has)) out.audience = "youtube";
  const cairn = has("cairn"), prof = has("professional");
  if (cairn && prof) out.tone = "cairn/professional";
  else if (cairn) out.tone = "cairn";
  else if (prof) out.tone = "professional";
  else {
    const t = ["measured", "columnist", "warm", "casual", "formal"]
      .find(has);
    if (t) out.tone = t;
  }
  if (["do not publish", "don't publish", "dont publish",
    "do not upload", "draft only", "no publish"].some(has)) {
    out.publish = false;
  } else if (has("publish") || has("upload")) out.publish = true;
  const TOPICS: [string[], string, string | null][] = [
    [["ai advance", "ai advances", "ai advancement"], "AI advance", "technology"],
    [["artificial intelligence"], "artificial intelligence", "technology"],
    [["equity trading"], "equity trading", "equities"],
    [["stock market", "equity market"], "equity market", "equities"],
    [["semiconductors", "semiconductor", "chips"], "semiconductors", "semiconductors"],
    [["cryptocurrency", "crypto", "bitcoin"], "crypto", null],
    [["real estate", "housing"], "real estate", "real estate"],
    [["biotechnology", "biotech", "healthcare"], "healthcare", "healthcare"],
    [["oil and gas", "energy"], "energy", "energy"],
    [["macroeconomics", "macro", "inflation", "interest rates", "interest rate"], "macroeconomics", null],
    [["investment", "investing"], "investment", null],
    [["ai"], "AI", "technology"],
  ];
  const topics: string[] = [], sectors: string[] = [];
  for (const [phrases, topic, sector] of TOPICS) {
    if (!phrases.some(has) || topics.includes(topic)) continue;
    if (topic === "AI" && topics.some((t) =>
      t.startsWith("AI") || t === "artificial intelligence")) continue;
    topics.push(topic);
    if (sector && !sectors.includes(sector)) sectors.push(sector);
  }
  for (const [phrases, sector] of [
    [["technology sector", "tech sector"], "technology"],
    [["financials", "banking sector"], "financials"],
    [["consumer sector"], "consumer"],
    [["industrials", "industrial"], "industrials"],
    [["healthcare sector"], "healthcare"],
    [["energy sector"], "energy"],
  ] as [string[], string][]) {
    if (phrases.some(has) && !sectors.includes(sector)) sectors.push(sector);
  }
  if (!topics.length) {
    const strip = new Set(("youtube you tube wechat weixin news articles " +
      "article headlines headline podcasts podcast publish upload cairn " +
      "professional measured columnist warm casual formal tone audience " +
      "for on and the a an video commentary make create about please " +
      "past last previous recent today yesterday this draft only " +
      "minutes minute mins min days day weeks week months month")
      .split(" "));
    const words = low.split(/[^a-z0-9]+/)
      .filter((w) => w.length > 1 && !strip.has(w) && Number.isNaN(Number(w)));
    if (words.length >= 1 && words.length <= 5) topics.push(words.join(" "));
  }
  if (topics.length) out.topics = topics;
  if (sectors.length) out.sectors = sectors;
  return out;
}

export interface SlashParamsPreview {
  name: string;
  params: Record<string, unknown>;
  sources: Record<string, string>;
  preview: string;
}

/** Parse `/r[name](explicit=params) prompt` against the known
 *  templates and resolve explicit > inferred > default. Null when
 *  the text is not a complete invocation of a known template. */
export function slashParamsPreview(
  text: string,
  templates: SlashWorkflowTemplate[],
): SlashParamsPreview | null {
  const m = text.trimStart().match(/^\/r\[([^\]]+)\](\([^)]*\))?\s*([\s\S]*)$/);
  if (!m) return null;
  const name = m[1].trim();
  const template = templates.find((t) => t.name === name);
  if (!template) return null;
  const specs = slashWorkflowParams(template);
  const explicit: Record<string, unknown> = {};
  if (m[2] && m[2].length > 2) {
    // name=value pairs; values JSON / quoted / bare (server is
    // authoritative -- unparsable pairs are skipped in preview).
    const body = m[2].slice(1, -1);
    const pairRe = /([A-Za-z_][A-Za-z0-9_-]*)\s*=\s*(\[[^\]]*\]|\{[^}]*\}|"[^"]*"|'[^']*'|[^,\s)]+)/g;
    let pair: RegExpExecArray | null;
    while ((pair = pairRe.exec(body))) {
      const raw = pair[2];
      try {
        explicit[pair[1]] = raw.startsWith("[") || raw.startsWith("{")
          || raw.startsWith('"') ? JSON.parse(raw)
          : raw.startsWith("'") ? raw.slice(1, -1)
          : raw === "true" ? true : raw === "false" ? false
          : Number.isNaN(Number(raw)) ? raw : Number(raw);
      } catch { /* preview only */ }
    }
  }
  const prompt = (m[3] ?? "").trim();
  const inferred = inferPromptParams(prompt);
  const params: Record<string, unknown> = {};
  const sources: Record<string, string> = {};
  for (const spec of specs) {
    if (spec.name === "resolved_params" || spec.name === "param_sources") {
      continue;
    }
    if (spec.name in explicit) {
      params[spec.name] = explicit[spec.name];
      sources[spec.name] = "explicit";
    } else if (spec.name === "prompt" && prompt) {
      params[spec.name] = prompt;
      sources[spec.name] = "prompt";
    } else if (INFERRED_FIELDS.has(spec.name) && spec.name in inferred) {
      params[spec.name] = inferred[spec.name];
      sources[spec.name] = "inferred";
    } else if (spec.default !== undefined) {
      params[spec.name] = spec.default;
      sources[spec.name] = "default";
    }
  }
  if (sources.period_days === "explicit"
      && typeof params.period_days === "number") {
    params.period = periodLabel(params.period_days);
    sources.period = "explicit";
  }
  const tgt = params.length_minutes, lo = params.length_min_minutes,
    hi = params.length_max_minutes;
  if (typeof tgt === "number" && typeof lo === "number" && tgt < lo) {
    params.length_min_minutes = tgt;
    sources.length_min_minutes = "derived";
  }
  if (typeof tgt === "number" && typeof hi === "number" && tgt > hi) {
    params.length_max_minutes = tgt;
    sources.length_max_minutes = "derived";
  }
  if ("topic_filter" in params && sources.topic_filter === "default"
      && ["explicit", "inferred"].includes(sources.topics)) {
    params.topic_filter = true;
    sources.topic_filter = "derived";
  }
  if ("topic" in params && sources.topic === "default"
      && ["explicit", "inferred"].includes(sources.topics)
      && Array.isArray(params.topics)) {
    params.topic = (params.topics as string[]).join(", ");
    sources.topic = "derived";
  }
  const parts = specs
    .filter((s) => !["resolved_params", "param_sources", "prompt"]
      .includes(s.name) && s.name in params)
    .map((s) => `${s.name}=${JSON.stringify(params[s.name])} (${sources[s.name]})`);
  return {
    name, params, sources,
    preview: `Resolved params (explicit > inferred > default): ${
      parts.join(", ")} · inference: deterministic_only`,
  };
}
