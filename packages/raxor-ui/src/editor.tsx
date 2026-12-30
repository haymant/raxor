import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { CodeBlock } from "./highlight.js";

/** Editor + Preview card (LI 2026-12-30): click a file in
 *  Explorer to edit with syntax highlighting and lightweight
 *  intelligence (outline, problems); non-editable types get
 *  an artifact-style preview (image/pdf/audio/video/binary). */

type Rest = (path: string, init?: RequestInit) => Promise<Response>;

const LANG: Record<string, string> = {
  ts: "typescript", tsx: "typescript", js: "javascript",
  jsx: "javascript", mjs: "javascript", rs: "rust", py: "python",
  sh: "bash", bash: "bash", zsh: "bash", json: "json",
  yaml: "yaml", yml: "yaml", toml: "yaml", md: "markdown",
  css: "css", html: "xml", xml: "xml", svg: "xml", sql: "sql",
  go: "go", diff: "diff", patch: "diff",
};
const PREVIEW: Record<string, string> = {
  png: "image", jpg: "image", jpeg: "image", gif: "image",
  webp: "image", svg: "image", pdf: "pdf", mp3: "audio",
  wav: "audio", m4a: "audio", ogg: "audio", mp4: "video",
  webm: "video", mov: "video", zip: "archive",
};
export function fileKind(path: string): { lang?: string; preview?: string } {
  const ext = path.split(".").pop()?.toLowerCase() ?? "";
  if (PREVIEW[ext] && ext !== "svg") return { preview: PREVIEW[ext] };
  return { lang: LANG[ext] ?? "text" };
}

export function outlineOf(content: string, lang?: string) {
  const out: { name: string; line: number; kind: string }[] = [];
  const pats: [RegExp, string][] = [
    [/^\s*(?:pub\s+)?(?:async\s+)?fn\s+(\w+)/, "fn"],
    [/^\s*(?:export\s+)?(?:async\s+)?function\s+(\w+)/, "function"],
    [/^\s*(?:export\s+)?(?:const|let)\s+(\w+)\s*=\s*(?:async\s*)?\(/, "function"],
    [/^\s*(?:pub\s+)?(?:struct|enum|trait|impl|class|interface|type)\s+(\w+)/, "type"],
    [/^\s*def\s+(\w+)/, "def"],
    [/^#{1,3}\s+(.+)/, "heading"],
  ];
  content.split("\n").forEach((line, i) => {
    for (const [re, kind] of pats) {
      const m = line.match(re);
      if (m) { out.push({ name: m[1], line: i + 1, kind }); break; }
    }
  });
  return out.slice(0, 100);
}

export function problemsOf(content: string, lang?: string) {
  const out: { line: number; message: string }[] = [];
  if (lang === "json") {
    try { JSON.parse(content); }
    catch (e: any) { out.push({ line: 1, message: `JSON: ${e.message}` }); }
  }
  let depth = 0;
  content.split("\n").forEach((line, i) => {
    if (/\t/.test(line) && lang !== "markdown")
      out.push({ line: i + 1, message: "tab character" });
    if (/ $/.test(line))
      out.push({ line: i + 1, message: "trailing whitespace" });
    for (const c of line) {
      if (c === "{") depth++;
      if (c === "}") depth--;
    }
    if (depth < 0) {
      out.push({ line: i + 1, message: "unbalanced closing brace" });
      depth = 0;
    }
  });
  if (depth > 0) out.push({ line: content.split("\n").length,
    message: `${depth} unclosed brace(s)` });
  return out.slice(0, 50);
}

export function EditorCard({ rest, workspaceId, path }: {
  rest: Rest; workspaceId?: string; path?: string;
}) {
  const [content, setContent] = useState("");
  const [saved, setSaved] = useState("");
  const [hash, setHash] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [previewUrl, setPreviewUrl] = useState("");
  const areaRef = useRef<HTMLTextAreaElement>(null);
  const kind = path ? fileKind(path) : {};
  const dirty = content !== saved;

  const load = useCallback(async () => {
    if (!workspaceId || !path) return;
    setError(""); setNotice("");
    if (kind.preview) {
      const r = await rest(
        `/workspaces/${workspaceId}/file/raw?path=${encodeURIComponent(path)}`);
      if (!r.ok) { setError(`Preview failed (${r.status})`); return; }
      const blob = await r.blob();
      setPreviewUrl((old) => {
        if (old) URL.revokeObjectURL(old);
        return URL.createObjectURL(blob);
      });
      return;
    }
    const r = await rest(
      `/workspaces/${workspaceId}/file?path=${encodeURIComponent(path)}`);
    const body = await r.json().catch(() => ({}));
    if (!r.ok) {
      // Binary/too-large: fall back to preview card.
      const raw = await rest(
        `/workspaces/${workspaceId}/file/raw?path=${encodeURIComponent(path)}`);
      if (raw.ok) {
        const blob = await raw.blob();
        setPreviewUrl(URL.createObjectURL(blob));
        setError(`${body?.error ?? "Not editable"} — preview only`);
      } else setError(body?.error ?? `Open failed (${r.status})`);
      return;
    }
    setContent(body.content ?? ""); setSaved(body.content ?? "");
    setHash(body.hash ?? "");
  }, [rest, workspaceId, path, kind.preview]);
  useEffect(() => { void load(); }, [load]);

  const save = async () => {
    if (!workspaceId || !path) return;
    let r: Response;
    try {
      r = await rest(`/workspaces/${workspaceId}/file`, {
        method: "PUT",
        body: JSON.stringify({ path, content, expected_hash: hash }),
      });
    } catch (e: any) {
      setError(`Save failed: ${e?.message ?? e}`); return;
    }
    const body = await r.json().catch(() => ({}));
    if (!r.ok) { setError(body?.error ?? `Save failed (${r.status})`); return; }
    setSaved(content); setHash(body.hash ?? "");
    setNotice("Saved"); setError("");
  };

  const outline = useMemo(
    () => outlineOf(content, kind.lang), [content, kind.lang]);
  const problems = useMemo(
    () => problemsOf(content, kind.lang), [content, kind.lang]);
  const lines = content.split("\n").length;

  if (!workspaceId || !path)
    return <div className="rx-dialog-content" data-slot="editor-card">
      <p className="hint">Click a file in Explorer to open it here.</p>
    </div>;

  return (
    <div className="rx-dialog-content rx-editor" data-slot="editor-card">
      <div className="rx-editor-head">
        <code>{path}</code>
        <span className="rx-status-chip">
          {kind.preview ?? kind.lang ?? "text"}</span>
        {dirty ? <span className="rx-status-chip">unsaved</span> : null}
        <span className="rx-composer-spacer" />
        {!kind.preview ? (
          <button type="button" className="btn" disabled={!dirty}
            onClick={() => void save()}>Save</button>
        ) : null}
        <button type="button" className="btn btn-ghost"
          onClick={() => void load()}>Reload</button>
      </div>
      {error ? <p className="hint" role="alert">{error}</p> : null}
      {notice ? <p className="hint">{notice}</p> : null}
      {previewUrl ? (
        <div data-slot="file-preview">
          {kind.preview === "image" || (!kind.preview && error)
            ? <img className="rx-artifact-img" src={previewUrl} alt={path} />
            : kind.preview === "pdf"
              ? <iframe className="rx-artifact-pdf" src={previewUrl} title={path} />
              : kind.preview === "audio"
                ? <audio controls src={previewUrl} />
                : kind.preview === "video"
                  ? <video className="rx-artifact-video" controls src={previewUrl} />
                  : <p className="hint">Binary/archive preview —
                      <a href={previewUrl} download={path.split("/").pop()}>
                        {" "}download</a></p>}
        </div>
      ) : (
        <>
          <div className="rx-editor-body">
            <pre className="rx-editor-gutter" aria-hidden>
              {Array.from({ length: lines }, (_, i) => i + 1).join("\n")}
            </pre>
            <div className="rx-editor-stack">
              <div className="rx-editor-highlight" aria-hidden>
                <CodeBlock code={content + "\n"} language={kind.lang} />
              </div>
              <textarea ref={areaRef} className="rx-editor-input"
                aria-label={`Edit ${path}`} spellCheck={false}
                value={content}
                onChange={(e) => setContent(e.target.value)}
                onKeyDown={(e) => {
                  if ((e.metaKey || e.ctrlKey) && e.key === "s") {
                    e.preventDefault(); void save();
                  }
                  if (e.key === "Tab") {
                    e.preventDefault();
                    const el = e.currentTarget;
                    const { selectionStart: s, selectionEnd: en } = el;
                    setContent(content.slice(0, s) + "  " + content.slice(en));
                    requestAnimationFrame(() => {
                      el.selectionStart = el.selectionEnd = s + 2;
                    });
                  }
                }} />
            </div>
          </div>
          <div className="rx-editor-intel">
            <details>
              <summary>Outline ({outline.length})</summary>
              {outline.map((o) => (
                <button key={`${o.line}-${o.name}`} type="button"
                  className="rx-editor-outline-item"
                  onClick={() => {
                    const el = areaRef.current;
                    if (!el) return;
                    const pos = content.split("\n")
                      .slice(0, o.line - 1).join("\n").length + 1;
                    el.focus(); el.setSelectionRange(pos, pos);
                  }}>
                  <span className="muted">{o.kind}</span> {o.name}
                  <span className="muted"> :{o.line}</span>
                </button>
              ))}
            </details>
            <details>
              <summary>Problems ({problems.length})</summary>
              {problems.map((p, i) => (
                <p key={i} className="hint">line {p.line}: {p.message}</p>
              ))}
              {!problems.length
                ? <p className="hint">No problems detected.</p> : null}
            </details>
          </div>
        </>
      )}
    </div>
  );
}
