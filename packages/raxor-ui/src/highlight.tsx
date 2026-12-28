import React, { useEffect, useRef, useState } from "react";

/**
 * B2 syntax highlighting: highlight.js core + a small language set,
 * lazy-loaded (dynamic import) only when a code block first renders,
 * so the initial bundle carries no highlighter. Unknown languages
 * and load failures degrade to plain text. Token colors come from
 * --rx-* variables (styles.css .hljs-*), so dark/light both work.
 */
type Hljs = {
  getLanguage: (name: string) => unknown;
  highlight: (code: string, opts: { language: string }) => { value: string };
};
let hljsPromise: Promise<Hljs> | null = null;

function loadHljs(): Promise<Hljs> {
  hljsPromise ??= (async () => {
    const core = (await import("highlight.js/lib/core")).default as any;
    const langs: [string, () => Promise<any>][] = [
      ["typescript", () => import("highlight.js/lib/languages/typescript")],
      ["javascript", () => import("highlight.js/lib/languages/javascript")],
      ["rust", () => import("highlight.js/lib/languages/rust")],
      ["python", () => import("highlight.js/lib/languages/python")],
      ["bash", () => import("highlight.js/lib/languages/bash")],
      ["json", () => import("highlight.js/lib/languages/json")],
      ["yaml", () => import("highlight.js/lib/languages/yaml")],
      ["markdown", () => import("highlight.js/lib/languages/markdown")],
      ["css", () => import("highlight.js/lib/languages/css")],
      ["xml", () => import("highlight.js/lib/languages/xml")],
      ["diff", () => import("highlight.js/lib/languages/diff")],
      ["sql", () => import("highlight.js/lib/languages/sql")],
      ["go", () => import("highlight.js/lib/languages/go")],
    ];
    for (const [name, load] of langs) {
      core.registerLanguage(name, (await load()).default);
    }
    // Common aliases.
    core.registerAliases(["ts", "tsx"], { languageName: "typescript" });
    core.registerAliases(["js", "jsx", "mjs"], { languageName: "javascript" });
    core.registerAliases(["rs"], { languageName: "rust" });
    core.registerAliases(["py"], { languageName: "python" });
    core.registerAliases(["sh", "shell", "zsh", "console"], { languageName: "bash" });
    core.registerAliases(["yml"], { languageName: "yaml" });
    core.registerAliases(["md"], { languageName: "markdown" });
    core.registerAliases(["html", "svg"], { languageName: "xml" });
    return core as Hljs;
  })();
  return hljsPromise;
}

/** Mermaid diagrams (LI 2026-12-25: Copilot emits ```mermaid
 *  xychart instead of a generative data part). Lazy-loaded like
 *  the highlighter; securityLevel strict (agent text is untrusted:
 *  no click handlers / raw HTML labels); render errors and
 *  mid-stream partial diagrams fall back to the source block. */
let mermaidPromise: Promise<any> | null = null;
let mermaidSeq = 0;
function loadMermaid(): Promise<any> {
  mermaidPromise ??= import("mermaid").then((m) => m.default);
  return mermaidPromise;
}

export function MermaidBlock({ code }: { code: string }) {
  const [svg, setSvg] = useState<string | null>(null);
  const lastGood = useRef<string | null>(null);
  // Lazy: mermaid render is heavy main-thread work; a long
  // history can hold many diagrams. Render only near the
  // viewport (source block shows until then).
  const hostRef = useRef<HTMLDivElement | null>(null);
  const [nearViewport, setNearViewport] = useState(false);
  useEffect(() => {
    const el = hostRef.current;
    if (!el || typeof IntersectionObserver === "undefined") {
      setNearViewport(true);
      return;
    }
    const io = new IntersectionObserver((entries) => {
      if (entries.some((e) => e.isIntersecting)) {
        setNearViewport(true);
        io.disconnect();
      }
    }, { rootMargin: "600px" });
    io.observe(el);
    return () => io.disconnect();
  }, []);
  useEffect(() => {
    if (!nearViewport) return;
    let live = true;
    // Debounce: streaming chunks re-render at most every 300ms,
    // and a partial diagram keeps the last good render.
    const timer = setTimeout(() => {
      loadMermaid().then(async (mermaid) => {
        if (!live) return;
        const dark = document.querySelector(
          '.rx-root[data-theme="dark"]') !== null;
        mermaid.initialize({
          startOnLoad: false,
          securityLevel: "strict",
          theme: dark ? "dark" : "default",
        });
        const id = `rx-mermaid-${++mermaidSeq}`;
        const rendered = await mermaid.render(id, code);
        if (!live) return;
        lastGood.current = rendered.svg;
        setSvg(rendered.svg);
      }).catch(() => {
        if (live && !lastGood.current) setSvg(null);
      });
    }, 300);
    return () => { live = false; clearTimeout(timer); };
  }, [code, nearViewport]);
  if (!svg) {
    return (
      <div ref={hostRef}>
        <pre className="rx-code-block rx-md-code" data-language="mermaid">
          <code>{code}</code>
        </pre>
      </div>
    );
  }
  return (
    <div ref={hostRef} className="rx-mermaid" data-slot="mermaid-diagram"
      role="img" aria-label="Mermaid diagram"
      dangerouslySetInnerHTML={{ __html: svg }} />
  );
}

export function CodeBlock({ code, language, className }: {
  code: string;
  language?: string;
  className?: string;
}) {
  const [html, setHtml] = useState<string | null>(null);
  const lang = (language ?? "").toLowerCase();
  if (lang === "mermaid") return <MermaidBlock code={code} />;
  useEffect(() => {
    let live = true;
    setHtml(null);
    if (!lang || lang === "text" || lang === "plaintext") return;
    // Highlighting is synchronous main-thread work. Huge blocks
    // (cat of a .d.ts, grep dumps) stay plain text — readable,
    // never a freeze — and normal blocks highlight on idle so a
    // page of them cannot block first paint / scroll.
    if (code.length > 30_000) return;
    let idleId: number | undefined;
    let timerId: ReturnType<typeof setTimeout> | undefined;
    const run = () => {
    loadHljs().then((hljs) => {
      if (!live || !hljs.getLanguage(lang)) return;
      try {
        let value = hljs.highlight(code, { language: lang }).value;
        // Diff +/- spans render display:block (full-width tint);
        // drop the newline after them or it adds a blank line.
        if (lang === "diff")
          value = value.replace(
            /(hljs-(?:addition|deletion)">[^<]*<\/span>)\n/g, "$1");
        setHtml(value);
      } catch { /* plain-text fallback */ }
    }).catch(() => undefined);
    };
    if (typeof requestIdleCallback === "function") {
      idleId = requestIdleCallback(run, { timeout: 1500 });
    } else {
      timerId = setTimeout(run, 50);
    }
    return () => {
      live = false;
      if (idleId !== undefined
          && typeof cancelIdleCallback === "function")
        cancelIdleCallback(idleId);
      if (timerId !== undefined) clearTimeout(timerId);
    };
  }, [code, lang]);
  return (
    <pre className={`rx-code-block${className ? ` ${className}` : ""}`}
      data-language={lang || undefined}
      data-highlighted={html ? "true" : undefined}>
      {html
        ? <code className="hljs" dangerouslySetInnerHTML={{ __html: html }} />
        : <code>{code}</code>}
    </pre>
  );
}

/** assistant-ui react-markdown SyntaxHighlighter override. */
export function MarkdownCodeHighlighter({ language, code }: {
  language: string; code: string;
}) {
  return <CodeBlock code={code} language={language} className="rx-md-code" />;
}

/** Guess a language for tool request/result payloads. */
export function guessCodeLanguage(text: string): string | undefined {
  const t = text.trimStart();
  if (t.length <= 30_000 && (t.startsWith("{") || t.startsWith("["))) {
    try { JSON.parse(t); return "json"; } catch { return undefined; }
  }
  return undefined;
}
