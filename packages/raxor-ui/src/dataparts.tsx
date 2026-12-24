import React from "react";

/**
 * Typed data parts (WAVES B8 citations / C3 generative UI).
 * Producers are agents/tools — the server validates payloads against
 * a static allowlist before they reach the UI (crates/raxor-server
 * dataparts.rs); these renderers re-validate defensively and return
 * null (state-only) for anything malformed, so a bad part can never
 * render as a card or a link. RAXOR never fabricates citations or
 * chart data.
 */

// ---------- B8: raxor.sources citations ----------
export interface RaxorSource {
  id: string;
  title: string;
  url?: string;
  publisher?: string;
  snippet?: string;
  publishedAt?: string;
}

const isHttpUrl = (url: unknown): url is string =>
  typeof url === "string"
  && (url.startsWith("https://") || url.startsWith("http://"))
  && !/\s/.test(url);

/** Parse a raxor.sources v1 payload; null = malformed (state-only). */
export function parseSources(data: any): RaxorSource[] | null {
  if (!data || typeof data !== "object" || Array.isArray(data)) return null;
  if (data.version !== undefined && data.version !== 1) return null;
  const raw = data.sources;
  if (!Array.isArray(raw) || raw.length === 0 || raw.length > 32) return null;
  const out: RaxorSource[] = [];
  const seen = new Set<string>();
  for (let i = 0; i < raw.length; i++) {
    const s = raw[i];
    if (!s || typeof s !== "object") return null;
    const title = typeof s.title === "string" ? s.title.trim() : "";
    if (!title || title.length > 300) return null;
    if (s.url !== undefined && s.url !== null && !isHttpUrl(s.url)) return null;
    const id = typeof s.id === "string" && s.id ? s.id : String(i + 1);
    if (seen.has(id)) return null;
    seen.add(id);
    out.push({
      id,
      title,
      ...(isHttpUrl(s.url) ? { url: s.url } : {}),
      ...(typeof s.publisher === "string" && s.publisher
        ? { publisher: s.publisher } : {}),
      ...(typeof s.snippet === "string" && s.snippet
        ? { snippet: s.snippet } : {}),
      ...(typeof s.publishedAt === "string" && s.publishedAt
        ? { publishedAt: s.publishedAt } : {}),
    });
  }
  return out;
}

/**
 * Rewrite inline citation markers `[n]` (1-based, matching the
 * message's raxor.sources part) to markdown links the citation
 * renderer turns into superscript chips. Only markers that resolve
 * to a real source are rewritten; code fences/inline code, markdown
 * links/reference links and images are left untouched. Without a
 * sources part the text is returned unchanged — citations are never
 * invented from bare brackets.
 */
export function linkifyCitations(text: string, sourceCount: number): string {
  if (!sourceCount || !text.includes("[")) return text;
  const rewrite = (segment: string) => segment.replace(
    /(?<![!\\[\]])\[(\d{1,2})\](?![(\]:])/g,
    (whole, n) => {
      const idx = Number(n);
      return idx >= 1 && idx <= sourceCount
        ? `[[${n}]](raxor-source:${idx})`
        : whole;
    },
  );
  // Split out fenced blocks and inline code spans; rewrite prose only.
  return text.split(/(```[\s\S]*?(?:```|$)|`[^`\n]*`)/g)
    .map((segment, i) => (i % 2 === 1 ? segment : rewrite(segment)))
    .join("");
}

/** Sources list under the assistant message (data-slot="sources"). */
export function SourcesView({ data }: { data: any }) {
  const sources = parseSources(data);
  if (!sources) return null; // malformed: state-only, never a card
  return (
    <section className="rx-sources" data-slot="sources" aria-label="Sources">
      <div className="rx-sources-title">Sources</div>
      <ol className="rx-sources-list">
        {sources.map((s, i) => (
          <li key={s.id} className="rx-source" data-source-id={s.id}>
            <span className="rx-source-index">[{i + 1}]</span>
            <span className="rx-source-body">
              {s.url ? (
                <a href={s.url} target="_blank" rel="noreferrer noopener">
                  {s.title}
                </a>
              ) : (
                <span>{s.title}</span>
              )}
              {(s.publisher || s.publishedAt) ? (
                <span className="rx-source-meta">
                  {" — "}{[s.publisher, s.publishedAt].filter(Boolean).join(" · ")}
                </span>
              ) : null}
              {s.snippet ? (
                <span className="rx-source-snippet">{s.snippet}</span>
              ) : null}
            </span>
          </li>
        ))}
      </ol>
    </section>
  );
}
