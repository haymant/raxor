import React, { useEffect, useState } from "react";
import { useAuiState } from "@assistant-ui/react";
import {
  MarkdownTextPrimitive, escapeCurrencyDollars,
} from "@assistant-ui/react-markdown";
import { MarkdownCodeHighlighter } from "./highlight.js";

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

const preprocessMath = (text: string) =>
  escapeCurrencyDollars(fenceDisplayMath(text));

/** $…$ inline or $$…$$ block present (cheap stream-time check). */
export function hasMath(text: string): boolean {
  return /\$\$[\s\S]+?\$\$|\$[^$\n]+?\$/.test(text);
}

export function AssistantMarkdown() {
  const text = useAuiState((s: any) =>
    s.part?.type === "text" ? String(s.part.text ?? "") : "");
  const [plugins, setPlugins] = useState<MathPlugins | null>(pluginsLoaded);
  const wantsMath = hasMath(text);
  useEffect(() => {
    if (!wantsMath || plugins) return;
    let live = true;
    loadMathPlugins()
      .then((p) => { if (live) setPlugins(p); })
      .catch(() => undefined); // raw TeX text fallback
    return () => { live = false; };
  }, [wantsMath, plugins]);
  return (
    <MarkdownTextPrimitive
      className="rx-md"
      components={{ SyntaxHighlighter: MarkdownCodeHighlighter }}
      remarkPlugins={plugins?.remark}
      rehypePlugins={plugins?.rehype}
      preprocess={preprocessMath}
    />
  );
}
