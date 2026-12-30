import React, { useCallback, useEffect, useState } from "react";
import {
  ChevronDown, ChevronRight, File, Folder, FolderOpen,
  GitBranch, RefreshCw,
} from "lucide-react";

/** Explorer + Source Control cards (LI 2026-12-30): VSCode
 *  left-panel UX in elements fold style — summary rows,
 *  expand in place, mono meta, status colours. Read-only. */

type Rest = (path: string, init?: RequestInit) => Promise<Response>;

interface TreeItem {
  name: string; path: string; kind: "dir" | "file";
  size: number | null; is_submodule: boolean; is_repo: boolean;
}

function fmtSize(n: number | null): string {
  if (n == null) return "";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

function TreeNode({ rest, workspaceId, item, depth, onOpenFile }: {
  rest: Rest; workspaceId: string; item: TreeItem; depth: number;
  onOpenFile?: (path: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [children, setChildren] = useState<TreeItem[] | null>(null);
  const toggle = () => {
    if (item.kind !== "dir") { onOpenFile?.(item.path); return; }
    setOpen((o) => !o);
    if (!children) {
      void (async () => {
        try {
          const r = await rest(
            `/workspaces/${workspaceId}/tree?path=${encodeURIComponent(item.path)}`);
          const body = await r.json().catch(() => ({}));
          setChildren(body?.items ?? []);
        } catch { setChildren([]); }
      })();
    }
  };
  return (
    <div>
      <button type="button" className="rx-tree-row"
        style={{ paddingLeft: 8 + depth * 14 }}
        aria-expanded={item.kind === "dir" ? open : undefined}
        title={item.path} onClick={toggle}>
        {item.kind === "dir"
          ? (open ? <ChevronDown size={13} aria-hidden />
            : <ChevronRight size={13} aria-hidden />)
          : <span className="rx-tree-spacer" />}
        {item.kind === "dir"
          ? (open ? <FolderOpen size={14} aria-hidden />
            : <Folder size={14} aria-hidden />)
          : <File size={14} aria-hidden />}
        <span className="rx-tree-name">{item.name}</span>
        {item.is_submodule
          ? <span className="rx-tree-badge">submodule</span>
          : item.is_repo ? <span className="rx-tree-badge">repo</span>
          : null}
        <span className="rx-tree-meta">{fmtSize(item.size)}</span>
      </button>
      {open && children ? children.map((c) => (
        <TreeNode key={c.path} rest={rest} workspaceId={workspaceId}
          item={c} depth={depth + 1} onOpenFile={onOpenFile} />
      )) : null}
      {open && !children
        ? <p className="hint" style={{ paddingLeft: 22 + depth * 14 }}>
            Loading…</p> : null}
    </div>
  );
}

export function ExplorerCard({ rest, workspaceId, onOpenFile }: {
  rest: Rest; workspaceId: string;
  onOpenFile?: (path: string) => void;
}) {
  const [items, setItems] = useState<TreeItem[] | null>(null);
  const [filter, setFilter] = useState("");
  const load = useCallback(() => {
    void (async () => {
      try {
        const r = await rest(`/workspaces/${workspaceId}/tree`);
        const body = await r.json().catch(() => ({}));
        setItems(body?.items ?? []);
      } catch { setItems([]); }
    })();
  }, [rest, workspaceId]);
  useEffect(load, [load]);
  if (!workspaceId) {
    return <div data-slot="explorer-card">
      <p className="hint">Select a workspace first.</p></div>;
  }
  const shown = (items ?? []).filter((i) =>
    !filter || i.name.toLowerCase().includes(filter.toLowerCase()));
  return (
    <div className="rx-explorer" data-slot="explorer-card">
      <div className="rx-card-toolbar">
        <input className="rx-card-filter" placeholder="Filter files…"
          aria-label="Filter files" value={filter}
          onChange={(e) => setFilter(e.target.value)} />
        <button type="button" className="rx-icon-btn"
          aria-label="Refresh explorer" title="Refresh" onClick={load}>
          <RefreshCw size={14} aria-hidden />
        </button>
      </div>
      {items === null ? <p className="hint">Loading…</p>
        : shown.length === 0 ? <p className="hint">No files.</p>
        : shown.map((i) => (
          <TreeNode key={i.path} rest={rest} workspaceId={workspaceId}
            item={i} depth={0} onOpenFile={onOpenFile} />
        ))}
    </div>
  );
}

interface GitChange { path: string; status: string }
interface GitDetail {
  branches: { name: string; current: boolean; upstream: string | null }[];
  log: { hash: string; date: string; author: string;
    subject: string; refs: string }[];
  submodules: { hash: string; path: string; state: string }[];
  repos: { path: string; is_submodule: boolean }[];
}

function Fold({ title, count, children, defaultOpen }: {
  title: string; count?: number; children: React.ReactNode;
  defaultOpen?: boolean;
}) {
  const [open, setOpen] = useState(!!defaultOpen);
  return (
    <div className="rx-scm-fold">
      <button type="button" className="rx-scm-fold-head"
        aria-expanded={open} onClick={() => setOpen((o) => !o)}>
        {open ? <ChevronDown size={13} aria-hidden />
          : <ChevronRight size={13} aria-hidden />}
        <span>{title}</span>
        {count != null
          ? <span className="rx-tree-badge">{count}</span> : null}
      </button>
      {open ? <div className="rx-scm-fold-body">{children}</div> : null}
    </div>
  );
}

export function SourceControlCard({ rest, workspaceId }: {
  rest: Rest; workspaceId: string;
}) {
  const [repo, setRepo] = useState("");
  const [status, setStatus] = useState<any>(null);
  const [detail, setDetail] = useState<GitDetail | null>(null);
  const load = useCallback(() => {
    void (async () => {
      try {
        const q = repo ? `?path=${encodeURIComponent(repo)}&fresh=1` : "?fresh=1";
        const [sr, dr] = await Promise.all([
          rest(`/workspaces/${workspaceId}/git-status${q}`),
          rest(`/workspaces/${workspaceId}/git-detail${
            repo ? `?path=${encodeURIComponent(repo)}` : ""}`),
        ]);
        setStatus(await sr.json().catch(() => null));
        setDetail(await dr.json().catch(() => null));
      } catch { /* keep last */ }
    })();
  }, [rest, workspaceId, repo]);
  useEffect(load, [load]);
  if (!workspaceId) {
    return <div data-slot="source-control-card">
      <p className="hint">Select a workspace first.</p></div>;
  }
  const changes: GitChange[] = status?.changes ?? [];
  const staged = changes.filter((c) =>
    c.status && c.status[0] !== "." && c.status[0] !== "?");
  const unstaged = changes.filter((c) =>
    c.status && c.status[1] && c.status[1] !== ".");
  const untracked = changes.filter((c) => c.status?.startsWith("?"));
  const changeRow = (c: GitChange) => (
    <div key={c.path + c.status} className="rx-tree-row rx-scm-change"
      title={c.path}>
      <span className="rx-scm-status">{c.status.trim() || "M"}</span>
      <span className="rx-tree-name">{c.path}</span>
    </div>
  );
  return (
    <div className="rx-scm" data-slot="source-control-card">
      <div className="rx-card-toolbar">
        <GitBranch size={14} aria-hidden />
        <span className="rx-scm-branch">
          {status?.branch ?? (status?.is_git === false
            ? "not a git repo" : "…")}
        </span>
        {status?.ahead || status?.behind ? (
          <span className="rx-tree-meta">
            ↑{status.ahead ?? 0} ↓{status.behind ?? 0}</span>
        ) : null}
        <span className="rx-composer-spacer" />
        <button type="button" className="rx-icon-btn"
          aria-label="Refresh source control" title="Refresh"
          onClick={load}>
          <RefreshCw size={14} aria-hidden />
        </button>
      </div>
      {(detail?.repos.length ?? 0) > 1 ? (
        <Fold title="Repositories" count={detail!.repos.length} defaultOpen>
          {detail!.repos.map((r) => (
            <button key={r.path || "."} type="button"
              className="rx-tree-row" aria-pressed={repo === r.path}
              onClick={() => setRepo(r.path)}>
              <GitBranch size={13} aria-hidden />
              <span className="rx-tree-name">{r.path || "(root)"}</span>
              {r.is_submodule
                ? <span className="rx-tree-badge">submodule</span> : null}
            </button>
          ))}
        </Fold>
      ) : null}
      <Fold title="Staged changes" count={staged.length} defaultOpen>
        {staged.length ? staged.map(changeRow)
          : <p className="hint">None.</p>}
      </Fold>
      <Fold title="Changes" count={unstaged.length} defaultOpen>
        {unstaged.length ? unstaged.map(changeRow)
          : <p className="hint">None.</p>}
      </Fold>
      <Fold title="Untracked" count={untracked.length}>
        {untracked.length ? untracked.map(changeRow)
          : <p className="hint">None.</p>}
      </Fold>
      <Fold title="Branches" count={detail?.branches.length}>
        {(detail?.branches ?? []).map((b) => (
          <div key={b.name} className="rx-tree-row" title={b.upstream ?? ""}>
            <GitBranch size={13} aria-hidden />
            <span className="rx-tree-name">
              {b.current ? "● " : ""}{b.name}</span>
            <span className="rx-tree-meta">{b.upstream ?? ""}</span>
          </div>
        ))}
      </Fold>
      <Fold title="History" count={detail?.log.length}>
        {(detail?.log ?? []).map((c) => (
          <div key={c.hash} className="rx-scm-commit"
            title={`${c.author} · ${c.date}${c.refs ? ` · ${c.refs}` : ""}`}>
            <span className="rx-scm-hash">{c.hash}</span>
            <span className="rx-tree-name">{c.subject}</span>
            <span className="rx-tree-meta">
              {c.date.slice(0, 10)}</span>
          </div>
        ))}
      </Fold>
      {(detail?.submodules.length ?? 0) > 0 ? (
        <Fold title="Submodules" count={detail!.submodules.length}>
          {detail!.submodules.map((m) => (
            <button key={m.path} type="button" className="rx-tree-row"
              title={`Open ${m.path} as repository`}
              onClick={() => setRepo(
                repo ? `${repo}/${m.path}` : m.path)}>
              <span className="rx-tree-name">{m.path}</span>
              <span className="rx-tree-badge">{m.state}</span>
              <span className="rx-tree-meta">{m.hash.slice(0, 7)}</span>
            </button>
          ))}
        </Fold>
      ) : null}
    </div>
  );
}
