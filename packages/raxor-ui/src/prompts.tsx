import React, { useCallback, useEffect, useState } from "react";
import { BookMarked, Pencil, Plus, Search, Trash2 } from "lucide-react";
import type { RestFn } from "./elements.js";
import { SectionTitle } from "./info.js";

/**
 * B7 prompt library: per-owner saved prompts (REST /saved-prompts,
 * owner = authenticated API key, no sharing). Save/search here;
 * insert into the composer from here or via the ⌘K command palette
 * (palette actions are built in RaxorChat from the same list).
 */
export interface SavedPrompt {
  id: string; title: string; body: string;
  owner_id?: string; updated_at?: string;
}

const items = (d: any): any[] => (Array.isArray(d) ? d : (d?.items ?? []));

/** Insert text into existing composer content: append on a new line
 *  when the composer already has text, else replace the empty draft. */
export function insertPromptText(existing: string, body: string): string {
  const cur = existing ?? "";
  if (!cur.trim()) return body;
  return `${cur.replace(/\s+$/, "")}\n${body}`;
}

export function SavedPromptsPanel({ rest, onInsert, onChanged }: {
  rest: RestFn;
  onInsert: (prompt: SavedPrompt) => void;
  onChanged?: () => void;
}) {
  const [prompts, setPrompts] = useState<SavedPrompt[]>([]);
  const [query, setQuery] = useState("");
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [editingId, setEditingId] = useState("");
  const [error, setError] = useState("");
  const [selectedId, setSelectedId] = useState("");
  const [notice, setNotice] = useState("");

  const load = useCallback(async (q: string) => {
    const r = await rest(
      `/saved-prompts${q.trim() ? `?q=${encodeURIComponent(q.trim())}` : ""}`)
      .catch(() => null);
    if (r?.ok) setPrompts(items(await r.json()));
  }, [rest]);
  useEffect(() => { void load(query); }, [load, query]);

  const save = async () => {
    setError(""); setNotice("");
    const payload = JSON.stringify({ title: title.trim(), body });
    const r = editingId
      ? await rest(`/saved-prompts/${editingId}`, { method: "PATCH", body: payload })
      : await rest("/saved-prompts", { method: "POST", body: payload });
    if (!r.ok) {
      const detail = await r.json().catch(() => ({}));
      setError(detail?.error ?? `Save failed (${r.status})`);
      return;
    }
    setNotice(editingId ? "Prompt updated." : "Prompt saved.");
    setTitle(""); setBody(""); setEditingId("");
    await load(query);
    onChanged?.();
  };

  const remove = async (p: SavedPrompt) => {
    const r = await rest(`/saved-prompts/${p.id}`, { method: "DELETE" });
    if (r.ok) {
      if (editingId === p.id) { setEditingId(""); setTitle(""); setBody(""); }
      await load(query);
      onChanged?.();
    }
  };

  const useComposerText = () => {
    const ta = document.querySelector<HTMLTextAreaElement>(".rx-composer-input");
    if (ta?.value.trim()) {
      setBody(ta.value);
      if (!title.trim()) setTitle(ta.value.trim().slice(0, 60));
    }
  };

  return (
    <div className="rx-dialog-content" aria-label="Prompt library">
      <SectionTitle title={<><BookMarked size={13} aria-hidden /> Saved prompts</>}
        info="Private to your API key (no sharing). Insert from here or via ⌘K." />
      <div className="rx-mono-label">Prompt library · {prompts.length}</div>
      <div className="rx-field-surface rx-prompt-search">
        <BookMarked size={14} aria-hidden />
        <Search size={14} aria-hidden />
        <input value={query} onChange={(e) => setQuery(e.target.value)}
          placeholder="Search prompts…" aria-label="Search prompts"
          role="combobox" aria-expanded="true" aria-controls="rx-prompt-listbox"
          onKeyDown={(e) => {
            const idx = prompts.findIndex((p) => p.id === selectedId);
            if (e.key === "ArrowDown") { e.preventDefault();
              setSelectedId(prompts[Math.min(idx + 1, prompts.length - 1)]?.id ?? ""); }
            if (e.key === "ArrowUp") { e.preventDefault();
              setSelectedId(prompts[Math.max(idx - 1, 0)]?.id ?? ""); }
            if (e.key === "Enter") { const p = prompts[idx] ?? prompts[0];
              if (p) onInsert(p); }
          }} />
        <span className="rx-mono-label">{prompts.length}</span>
      </div>
      <div className="rx-prompt-listbox" id="rx-prompt-listbox" role="listbox"
        aria-label="Saved prompts" data-slot="saved-prompts">
        {prompts.map((p) => (
          <button key={p.id} type="button" role="option"
            aria-selected={p.id === selectedId}
            className="rx-prompt-option"
            aria-label={`Select prompt ${p.title}`}
            onClick={() => setSelectedId(p.id)}
            onDoubleClick={() => onInsert(p)}>
            <BookMarked size={13} aria-hidden />
            <span style={{ flex: 1, minWidth: 0, overflow: "hidden",
              textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
              <strong>{p.title}</strong>
              <span className="muted"> · {p.body.slice(0, 60)}</span>
            </span>
            <span className="rx-mono-label">{p.body.length} ch</span>
          </button>
        ))}
        {!prompts.length ? (
          <p className="hint">{query.trim()
            ? "No prompts match your search."
            : "No saved prompts yet — save one below."}</p>
        ) : null}
      </div>
      {(() => { const p = prompts.find((x) => x.id === selectedId) ?? prompts[0];
        if (!p) return null;
        const vars = [...new Set([...p.body.matchAll(/\{\{?(\w+)\}?\}/g)]
          .map((m) => m[1]))];
        return (
          <div className="rx-field-surface" data-slot="prompt-preview">
            <div className="rx-mono-label">Preview · {p.title}</div>
            <p style={{ whiteSpace: "pre-wrap", margin: "6px 0" }}>{p.body}</p>
            <div style={{ display: "flex", gap: 6, flexWrap: "wrap",
              alignItems: "center" }}>
              {vars.map((v) => <span key={v} className="rx-var-chip">{`{${v}}`}</span>)}
              <span style={{ flex: 1 }} />
              <button type="button" className="ghost-btn"
                aria-label={`Insert prompt ${p.title}`}
                onClick={() => onInsert(p)}>Insert ⏎</button>
              <button type="button" className="ghost-btn"
                aria-label={`Edit prompt ${p.title}`}
                onClick={() => { setEditingId(p.id); setTitle(p.title); setBody(p.body); }}>
                <Pencil size={13} /></button>
              <button type="button" className="ghost-btn"
                aria-label={`Delete prompt ${p.title}`}
                onClick={() => void remove(p)}><Trash2 size={13} /></button>
            </div>
          </div>); })()}
      <label className="field">
        <span>{editingId ? "Edit title" : "New prompt title"}</span>
        <input value={title} onChange={(e) => setTitle(e.target.value)}
          placeholder="e.g. Review checklist" aria-label="Prompt title" />
      </label>
      <label className="field">
        <span>Prompt body</span>
        <textarea value={body} onChange={(e) => setBody(e.target.value)}
          placeholder="Prompt text inserted into the composer…"
          aria-label="Prompt body" rows={4} />
      </label>
      <div className="rx-dialog-actions">
        <button type="button" className="btn btn-ghost" onClick={useComposerText}>
          Use current composer text
        </button>
        {editingId ? (
          <button type="button" className="btn btn-ghost" onClick={() => {
            setEditingId(""); setTitle(""); setBody("");
          }}>Cancel edit</button>
        ) : null}
        <button type="button" className="btn btn-primary"
          disabled={!title.trim() || !body.trim()}
          onClick={() => void save()}>
          <Plus size={14} aria-hidden /> {editingId ? "Update prompt" : "Save prompt"}
        </button>
      </div>
      {notice ? <p className="hint" role="status">{notice}</p> : null}
      {error ? <p className="rx-error" role="alert">{error}</p> : null}
    </div>
  );
}
