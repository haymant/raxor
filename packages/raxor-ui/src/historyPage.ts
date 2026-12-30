import {
  branchHeadId, branchParents, sortBranchRows, type BranchRow,
} from "./branches.js";

/**
 * Server-paginated chat history (LI 2026-12-28: lazy loading is
 * mandatory — reloading a long chat froze the browser, "Page
 * Unresponsive", when the whole history rendered at once).
 *
 * The chat surface loads only the latest page from
 * GET /conversations/{id}/messages?limit=30 and walks older pages
 * on scroll-up (cursor in page.next_before). This module holds
 * the pure merge/convert logic so it is unit-testable without a
 * runtime.
 *
 * Branch/Petri/search implications, labelled rather than hidden:
 * - BranchPicker only sees forks inside the loaded pages; older
 *   fork points appear as earlier pages load. A message whose
 *   parent is in an unloaded page roots the loaded window (never
 *   chained to a sibling branch row).
 * - Petri projection + workflow conversion still fetch the full
 *   history on demand (generic /messages list) when their dialog
 *   opens; they are not part of initial chat render. Petri anchor
 *   clicks into unloaded history dispatch
 *   `raxor:expand-history`, which loads every page, then retries.
 * - Browser find-in-page only searches loaded pages (and opened
 *   tool/reasoning details); there is no server search yet.
 */
export const HISTORY_PAGE_SIZE = 30;

export interface HistoryPageInfo {
  hasMore: boolean;
  total: number;
  loaded: number;
  loading: boolean;
  error: string;
}

/** Merge an older page into the loaded rows: dedupe by id (a page
 *  boundary can repeat a row when a run persisted mid-scroll),
 *  chronological by sequence then created_at. */
export function mergeHistoryRows(
  older: BranchRow[], loaded: BranchRow[],
): BranchRow[] {
  const byId = new Map<string, BranchRow>();
  for (const row of [...older, ...loaded]) {
    if (row?.id) byId.set(row.id, row);
  }
  return [...byId.values()].sort((a, b) =>
    (a.sequence ?? 0) - (b.sequence ?? 0)
    || String(a.created_at ?? "").localeCompare(String(b.created_at ?? ""))
    || String(a.id).localeCompare(String(b.id)));
}

function rowElapsedMs(r: any): number | null {
  const start = Date.parse(r.run_started_at ?? "");
  const end = Date.parse(r.run_completed_at ?? "");
  return Number.isFinite(start) && Number.isFinite(end) && end >= start
    ? end - start : null;
}

/** Persisted rows -> assistant-ui messages. Durable parts
 *  (reasoning/tool/approval) restore the full rendered message;
 *  pre-parts rows fall back to text. Legacy acp.* spec-sheet
 *  parts never render. Empty rows drop out. */
export function convertHistoryRows(
  rows: BranchRow[],
  runTiming: Map<string, number>,
  runBranchMode: Map<string, string>,
): { messages: any[]; keptRows: BranchRow[] } {
  const visibleRows = sortBranchRows(rows).filter((r: any) => {
    const c = r.content_json ?? r.content ?? {};
    const text = String(c.text ?? "");
    return !String(c.name ?? "").startsWith("acp")
      && !text.startsWith("acp.session_update");
  });
  const messages = visibleRows
    .map((r: any) => {
      const text = String((r.content_json ?? r.content)?.text ?? "");
      const rawParts = r.parts_json ?? r.parts;
      const parts = Array.isArray(rawParts)
        ? rawParts.filter((p: any) =>
            !(p?.type === "tool-call"
              && String(p.toolName ?? "").startsWith("acp."))
            && !(p?.type === "data"
              && String(p.name ?? "").startsWith("acp")))
        : null;
      return {
        id: r.id, role: r.role,
        // thread.import (load-earlier) does not normalize like
        // the history-adapter load does: assistant messages
        // without status crash toMessagePartStatus.
        ...(r.role === "assistant"
          ? { status: { type: "complete", reason: "stop" } }
          : {}),
        createdAt: r.created_at ? new Date(r.created_at) : new Date(),
        metadata: { custom: {
          raxorCreatedAt: r.created_at ?? null,
          runId: r.run_id ?? null,
          sequence: r.sequence ?? null,
          // Run timing/branch mode ride the history page rows
          // (server LEFT JOIN); maps remain as a fallback.
          elapsedMs: (r.run_id ? runTiming.get(r.run_id) : undefined)
            ?? rowElapsedMs(r),
          branchId: r.branch_id ?? null,
          parentMessageId: r.parent_message_id ?? null,
          editedFromMessageId: r.edited_from_message_id ?? null,
          branchSessionMode: r.run_branch_session_mode
            ?? (r.run_id ? runBranchMode.get(r.run_id) ?? null : null),
        } },
        content: parts?.length ? parts : [{ type: "text", text }],
      };
    })
    .filter((m: any) => m.content.length
      && !(m.content.length === 1 && m.content[0].type === "text"
        && !m.content[0].text));
  const keptIds = new Set(messages.map((m: any) => m.id));
  return {
    messages,
    keptRows: visibleRows.filter((r: any) => keptIds.has(r.id)),
  };
}

/** Branchable repository items for the loaded rows plus any live
 *  (not-yet-persisted / optimistic) items exported from the
 *  runtime, so loading an older page mid-session never drops the
 *  current run's messages. Head: explicit headId (live export)
 *  wins, else the persisted active head when loaded, else the
 *  newest loaded row. */
export function buildHistoryItems(
  rows: BranchRow[],
  runTiming: Map<string, number>,
  runBranchMode: Map<string, string>,
  opts: {
    activeHeadId?: string | null;
    liveItems?: { message: any; parentId: string | null }[];
    headId?: string | null;
  } = {},
): { items: { message: any; parentId: string | null }[];
     headId: string | null; keptRows: BranchRow[] } {
  const { messages, keptRows } = convertHistoryRows(
    rows, runTiming, runBranchMode);
  const parents = branchParents(keptRows);
  const persistedIds = new Set(messages.map((m: any) => m.id));
  const live = (opts.liveItems ?? []).filter(
    (item) => item?.message?.id && !persistedIds.has(item.message.id));
  const items = [
    ...messages.map((m: any) => ({
      message: m, parentId: parents.get(m.id) ?? null,
    })),
    ...live,
  ];
  const headId = opts.headId
    ?? branchHeadId(keptRows, opts.activeHeadId ?? null);
  return { items, headId, keptRows };
}

// Context-ring idle estimate: counting thread chars must not
// JSON.stringify every tool result on every store update (during
// reattach replay that is O(events × history size) on the main
// thread). Part objects are stable for settled messages, so cache
// per part object in a WeakMap; only the streaming message's new
// parts are counted fresh.
const partCharCache = new WeakMap<object, number>();

export function partCharCount(part: any): number {
  if (!part || typeof part !== "object") return 0;
  const cached = partCharCache.get(part);
  if (cached !== undefined) return cached;
  let n = 0;
  if (part.type === "text" || part.type === "reasoning") {
    n = String(part.text ?? "").length;
  } else if (part.type === "tool-call") {
    n = String(part.argsText ?? "").length
      + (typeof part.result === "string"
        ? part.result.length
        : JSON.stringify(part.result ?? "").length);
  }
  partCharCache.set(part, n);
  return n;
}

export function threadCharCount(
  messages: readonly any[], composerText = "",
): number {
  let n = composerText.length;
  for (const m of messages ?? []) {
    for (const p of m?.content ?? []) n += partCharCount(p);
  }
  return n;
}
