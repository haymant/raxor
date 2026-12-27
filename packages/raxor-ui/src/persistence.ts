/**
 * Reload persistence (LI 2026-12-27): connection auto-restore and
 * per-conversation profile/workspace selection.
 *
 * The API token itself stays in sessionStorage (tab-scoped, never
 * localStorage); only the auto-connect preference and the
 * profile/workspace ids persist in localStorage.
 */
export interface ConversationSelection {
  profileId?: string;
  workspaceId?: string;
}

export const AUTO_CONNECT_KEY = "raxor-auto-connect";
export const selectionKey = (conversationId: string) =>
  `raxor-selection:${conversationId}`;

export function loadSelection(
  conversationId: string,
  storage: Pick<Storage, "getItem"> = localStorage,
): ConversationSelection {
  try {
    const raw = storage.getItem(selectionKey(conversationId));
    if (!raw) return {};
    const parsed = JSON.parse(raw);
    return {
      profileId: typeof parsed?.profileId === "string" && parsed.profileId
        ? parsed.profileId : undefined,
      workspaceId: typeof parsed?.workspaceId === "string"
        ? parsed.workspaceId : undefined,
    };
  } catch {
    return {};
  }
}

export function saveSelection(
  conversationId: string,
  selection: ConversationSelection,
  storage: Pick<Storage, "setItem"> = localStorage,
): void {
  try {
    storage.setItem(selectionKey(conversationId), JSON.stringify({
      profileId: selection.profileId ?? "",
      workspaceId: selection.workspaceId ?? "",
    }));
  } catch { /* private mode: selection applies for the session */ }
}

/** Auto-connect on reload only when a token is already present
 *  (sessionStorage / host prop) and the user has not explicitly
 *  disconnected since. */
export function shouldAutoConnect(input: {
  token: string;
  autoConnectPref: string | null;
}): boolean {
  return !!input.token.trim() && input.autoConnectPref !== "0";
}
