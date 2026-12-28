/**
 * C1 message edit / branching (client side). Persisted messages form
 * a tree via parent_message_id; editing a user message appends a
 * sibling on a new branch_id (original retained). History hydration
 * feeds assistant-ui's branchable repository so BranchPicker can
 * navigate both branches after reload; the conversation's
 * active_head_message_id selects the reopened branch.
 */

export interface BranchRow {
  id: string;
  role: string;
  sequence?: number;
  parent_message_id?: string | null;
  branch_id?: string | null;
  edited_from_message_id?: string | null;
  [key: string]: any;
}

/** Parent of each row: explicit parent_message_id, else legacy
 *  linear chain (previous row) for pre-branching history. A parent
 *  outside the loaded row set (server-paginated history: parent in
 *  an unloaded older page) roots the loaded window — chaining to
 *  the previous row could pull a sibling branch into the visible
 *  path. The connection appears when the older page loads. */
/** Chronological order regardless of API order: the generic list
 *  endpoint returns created_at DESC (newest first), so unsorted
 *  fallback parents/head pointed at NEWER messages and the
 *  BranchPicker tree was inverted (clicks no-oped). */
export function sortBranchRows(rows: BranchRow[]): BranchRow[] {
  return [...rows].sort((a, b) =>
    (a.sequence ?? 0) - (b.sequence ?? 0));
}

export function branchParents(input: BranchRow[]): Map<string, string | null> {
  const rows = sortBranchRows(input);
  const ids = new Set(rows.map((r) => r.id));
  const parents = new Map<string, string | null>();
  rows.forEach((row, i) => {
    const explicit = row.parent_message_id;
    if (explicit && ids.has(explicit)) {
      parents.set(row.id, explicit);
    } else if (explicit) {
      parents.set(row.id, null);
    } else if (row.branch_id && row.branch_id !== "main"
      && !row.branch_id.startsWith("workflow:")) {
      // Fork root (edited first message): parent is null by design.
      // workflow:<run> rows are agent_task anchors inside the same
      // conversation, not forks — chain them linearly so the
      // workflow chat projection stays on the visible path.
      parents.set(row.id, null);
    } else {
      parents.set(row.id, i > 0 ? rows[i - 1].id : null);
    }
  });
  return parents;
}

/** Head to reopen: persisted active head when visible, else the
 *  last row (newest message overall). */
export function branchHeadId(
  rows: BranchRow[], activeHeadId?: string | null,
): string | null {
  if (activeHeadId && rows.some((r) => r.id === activeHeadId)) {
    return activeHeadId;
  }
  const sorted = sortBranchRows(rows);
  return sorted.length ? sorted[sorted.length - 1].id : null;
}

/** Visible path (root..head) for a head message. */
export function branchPathIds(
  rows: BranchRow[], headId: string | null,
): string[] {
  if (!headId) return [];
  const parents = branchParents(rows);
  const path: string[] = [];
  const seen = new Set<string>();
  let cur: string | null = headId;
  while (cur && !seen.has(cur)) {
    seen.add(cur);
    path.push(cur);
    cur = parents.get(cur) ?? null;
  }
  return path.reverse();
}

export function branchSessionLabel(mode?: string | null): string | null {
  switch (mode) {
    case "resumed":
      return "branch · ACP session resumed from source session "
        + "(agent context may include the original branch beyond "
        + "the fork point)";
    case "loaded":
      return "branch · ACP session loaded from source session "
        + "(agent context may include the original branch beyond "
        + "the fork point)";
    case "seeded-history":
      return "branch · new ACP session seeded with labelled branch "
        + "history (summary, not the original session)";
    case "continued":
      return "branch · continued on this branch's ACP session";
    default:
      return null;
  }
}
