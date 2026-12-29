import React, { useEffect, useState } from "react";
import { useAuiState } from "@assistant-ui/react";
import {
  MarkdownTextPrimitive, escapeCurrencyDollars,
} from "@assistant-ui/react-markdown";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { MarkdownCodeHighlighter } from "./highlight.js";
import { linkifyCitations, parseSources, type RaxorSource } from "./dataparts.js";

/**
 * B3 LaTeX/math: remark-math + rehype-katex, assistant text only
 * (user bubbles keep plain markdown, so a user's own $…$ is never
 * reinterpreted). Plugins + KaTeX CSS/fonts are lazy-loaded
 * (dynamic import) only when an assistant part first contains
 * $…$ / $$…$$, so math-free chats carry none of it — same pattern
 * as B2 highlighting. Until the chunk lands the raw TeX shows as
 * text; once loaded it re-renders in place.
 *
 * Sanitized: no rehype-raw is ever added, so raw HTML in assistant
 * text stays inert (react-markdown drops it), and KaTeX runs with
 * trust:false (no \href/\includegraphics/\htmlClass escapes) and
 * throwOnError:false (bad TeX degrades to its source, never throws
 * into the stream). Currency amounts ($5, $19.99) are escaped by
 * preprocess so prices are not eaten as inline math.
 */
type MathPlugins = { remark: any[]; rehype: any[] };
let pluginsPromise: Promise<MathPlugins> | null = null;
let pluginsLoaded: MathPlugins | null = null;

function loadMathPlugins(): Promise<MathPlugins> {
  pluginsPromise ??= (async () => {
    const [remarkMath, rehypeKatex] = await Promise.all([
      import("remark-math"),
      import("rehype-katex"),
      // Lazy CSS (+ its font files via the host bundler).
      import("katex/dist/katex.min.css"),
    ]);
    pluginsLoaded = {
      remark: [remarkMath.default],
      rehype: [[rehypeKatex.default, {
        trust: false,
        throwOnError: false,
        strict: "ignore",
      }]],
    };
    return pluginsLoaded;
  })();
  return pluginsPromise;
}

/** remark-math only treats $$ as display math in fence form
 *  ($$ on its own lines); agents commonly emit single-line
 *  $$…$$ paragraphs. Rewrite those to fence form, leaving code
 *  fences untouched. Inline $…$ is left alone. */
export function fenceDisplayMath(text: string): string {
  let inFence = false;
  return text.split("\n").map((line) => {
    if (/^\s*(```|~~~)/.test(line)) { inFence = !inFence; return line; }
    if (inFence) return line;
    const m = line.match(/^(\s*)\$\$(.+?)\$\$\s*$/);
    if (!m || m[2].includes("$$") || !m[2].trim()) return line;
    return `${m[1]}$$\n${m[1]}${m[2].trim()}\n${m[1]}$$`;
  }).join("\n");
}

/** Agents (Copilot, LI 2026-12-25) emit TeX delimiters \(…\) and
 *  \[…\]; remark-math only knows $/$$ and markdown eats the
 *  backslash, leaving raw "[ \frac… ]". Rewrite to $/$$ outside
 *  code fences and inline code spans. */
export function normalizeMathDelimiters(text: string): string {
  const convert = (seg: string) => seg
    .replace(/\\\[([\s\S]+?)\\\]/g, (_m, body: string) =>
      body.includes("$$") ? _m : `\n\n$$\n${body.trim()}\n$$\n\n`)
    .replace(/\\\(([^$\n]+?)\\\)/g, (_m, body: string) =>
      body.trim() ? `$${body.trim()}$` : _m);
  // Protect fenced blocks, then inline code spans within the rest.
  return text.split(/(```[\s\S]*?(?:```|$)|~~~[\s\S]*?(?:~~~|$))/g)
    .map((part, i) => i % 2 === 1 ? part
      : part.split(/(`[^`\n]*`)/g)
        .map((seg, j) => j % 2 === 1 ? seg : convert(seg)).join(""))
    .join("");
}

/** Agents sometimes collapse a GFM table onto one line
 *  ("| Item | Qty | | --- | ---: | | Apples | 12 |", LI
 *  2026-12-25). remark-gfm needs one row per line; split a
 *  single-line table back into rows when the second row is a
 *  separator row. Proper multi-line tables are untouched. */
export function normalizeInlineTable(text: string): string {
  let inFence = false;
  return text.split("\n").map((line) => {
    if (/^\s*(```|~~~)/.test(line)) { inFence = !inFence; return line; }
    if (inFence) return line;
    const trimmed = line.trim();
    if (!trimmed.includes("| |")) return line;
    // Prose may precede the table on the same line ("Hello. | Item
    // | …"): keep it as its own paragraph before the rows.
    const start = trimmed.indexOf("|");
    if (start < 0) return line;
    const prefix = trimmed.slice(0, start).trim();
    const rows = trimmed.slice(start).split("| |").map((r) =>
      r.replace(/^\|/, "").replace(/\|$/, "").trim());
    if (rows.length < 2) return line;
    const separator = rows[1].split("|").map((c) => c.trim());
    if (!separator.every((c) => /^:?-{3,}:?$/.test(c))) return line;
    const table = rows.map((r) => `| ${r} |`).join("\n");
    return prefix ? `${prefix}\n\n${table}` : table;
  }).join("\n");
}

/** Rounds separated by tool calls used to merge live (and in
 *  legacy persisted parts) into one paragraph with no break:
 *  "...wire everything together.The missing pieces are..."
 *  (LI 2026-12-29). New runs carry an explicit paragraph break
 *  in the delta; this repairs already-merged text at render:
 *  a sentence end immediately followed by a capital starts a
 *  new paragraph. Code fences/spans are protected. */
export function insertRoundBreaks(text: string): string {
  const convert = (seg: string) => seg.replace(
    /([.!?]["'”’)\]]?)(?=[A-Z])/g, "$1\n\n");
  return text.split(/(```[\s\S]*?(?:```|$)|~~~[\s\S]*?(?:~~~|$))/g)
    .map((part, i) => i % 2 === 1 ? part
      : part.split(/(`[^`\n]*`)/g)
        .map((seg, j) => j % 2 === 1 ? seg : convert(seg)).join(""))
    .join("");
}

const preprocessMath = (text: string) =>
  normalizeInlineTable(insertRoundBreaks(
    normalizeMathDelimiters(escapeCurrencyDollars(fenceDisplayMath(text)))));

/** $…$ / $$…$$ / \(…\) / \[…\] present (cheap stream-time check). */
export function hasMath(text: string): boolean {
  return /\$\$[\s\S]+?\$\$|\$[^$\n]+?\$|\\\([\s\S]+?\\\)|\\\[[\s\S]+?\\\]/
    .test(text);
}

function useMathPlugins(text: string): MathPlugins | null {
  const [plugins, setPlugins] = useState<MathPlugins | null>(pluginsLoaded);
  const wantsMath = hasMath(text);
  useEffect(() => {
    if (!wantsMath || plugins) return;
    let live = true;
    loadMathPlugins()
      .then((p) => { if (live) setPlugins(p); })
      .catch(() => undefined);
    return () => { live = false; };
  }, [wantsMath, plugins]);
  return plugins;
}

/** Reasoning text: same markdown+math pipeline as assistant text
 *  (LI 2026-12-25: formula in Reasoning rendered raw). Prop-driven
 *  so run-inspector replay works outside a message-part context. */
export function ReasoningMarkdown({ text }: { text: string }) {
  const plugins = useMathPlugins(text ?? "");
  return (
    <div className="rx-md">
      <ReactMarkdown
        remarkPlugins={[remarkGfm, ...(plugins?.remark ?? [])]}
        rehypePlugins={plugins?.rehype}
        urlTransform={(url: string) =>
          /^(https?|mailto|tel):/i.test(url) || /^[#/]/.test(url) ? url : ""}
      >
        {preprocessMath(text ?? "")}
      </ReactMarkdown>
    </div>
  );
}

export function AssistantMarkdown() {
  const text = useAuiState((s: any) =>
    s.part?.type === "text" ? String(s.part.text ?? "") : "");
  // B8 inline citations: [n] markers resolve against this message's
  // raxor.sources data part (producer-sent, server-validated). No
  // sources part -> brackets stay literal text.
  const sourcesKey = useAuiState((s: any) => {
    const parts = s.message?.content ?? [];
    const part = parts.find((p: any) =>
      p?.type === "data" && p?.name === "raxor.sources");
    return part ? JSON.stringify(part.data ?? null) : "";
  });
  const sources: RaxorSource[] = React.useMemo(() => {
    if (!sourcesKey) return [];
    try { return parseSources(JSON.parse(sourcesKey)) ?? []; }
    catch { return []; }
  }, [sourcesKey]);
  const plugins = useMathPlugins(text);
  const preprocess = React.useCallback(
    (t: string) => linkifyCitations(preprocessMath(t), sources.length),
    [sources.length],
  );
  const components = React.useMemo(() => ({
    SyntaxHighlighter: MarkdownCodeHighlighter,
    // Citation chips: raxor-source:n links (from linkifyCitations)
    // render as superscript [n] linking to the source URL when the
    // producer gave one; ordinary links keep default behaviour.
    a: ({ href, children, ...rest }: any) => {
      const m = typeof href === "string"
        ? href.match(/^raxor-source:(\d+)$/) : null;
      if (m) {
        const source = sources[Number(m[1]) - 1];
        const label = `[${m[1]}]`;
        return (
          <sup className="rx-citation" data-slot="inline-citation">
            {source?.url ? (
              <a href={source.url} target="_blank" rel="noreferrer noopener"
                title={source.title} aria-label={`Source ${m[1]}: ${source.title}`}>
                {label}
              </a>
            ) : (
              <span title={source?.title}>{label}</span>
            )}
          </sup>
        );
      }
      return <a href={href} {...rest}>{children}</a>;
    },
  }), [sources]);
  return (
    <MarkdownTextPrimitive
      className="rx-md"
      // react-markdown strips unknown protocols; keep our citation
      // scheme, apply the usual allowlist to everything else.
      urlTransform={(url: string) =>
        /^raxor-source:\d+$/.test(url)
        || /^(https?|mailto|tel):/i.test(url)
        || /^[#/]/.test(url) ? url : ""}
      components={components as any}
      remarkPlugins={[remarkGfm, ...(plugins?.remark ?? [])]}
      rehypePlugins={plugins?.rehype}
      preprocess={preprocess}
    />
  );
}
