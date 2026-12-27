/**
 * Reload persistence (LI 2026-12-27): connection auto-restore and
 * per-conversation profile/workspace selection.
 *
 * Token storage (revised after LI's reload still failed): the
 * first version kept the API token in sessionStorage only, which
 * survives a same-tab reload but NOT a new tab, a browser
 * restart, or a Tauri/webview relaunch — auto-connect then never
 * fired and the ACP service dialog reopened. Now connecting
 * offers "Remember connection on this device" (checkbox in the
 * connection dialog, default ON, shown before Connect):
 *  - remembered: token in localStorage; reload, new tab and
 *    browser restart all auto-connect. Tradeoff, stated in the
 *    dialog: any script running on this origin can read
 *    localStorage, so a remembered token is only as safe as the
 *    origin — appropriate for the local/Tauri single-user
 *    deployment, opt out on shared machines.
 *  - not remembered: token in sessionStorage only (tab-scoped);
 *    same-tab reload still auto-connects, new tab/restart asks
 *    for the key again.
 * Explicit Disconnect stops auto-connect and forgets the
 * remembered (localStorage) token; the tab's session copy stays
 * so a manual reconnect in the same tab is one click. A 401
 * clears both copies so a stale token cannot loop.
 * A host-supplied apiKey prop is never persisted — the host owns
 * it. All of this is per-origin: the Vite dev origin, a
 * server-served origin and the Tauri webview each have separate
 * storage and remember separately.
 */
export interface ConversationSelection {
  profileId?: string;
  workspaceId?: string;
}

export const AUTO_CONNECT_KEY = "raxor-auto-connect";
export const TOKEN_KEY = "raxor-token";
export const REMEMBER_KEY = "raxor-remember-connection";
export const selectionKey = (conversationId: string) =>
  `raxor-selection:${conversationId}`;

type Getter = Pick<Storage, "getItem">;
type Setter = Pick<Storage, "setItem" | "removeItem">;

export interface TokenStorages {
  session: Getter & Setter;
  local: Getter & Setter;
}

const browserStorages = (): TokenStorages => ({
  session: sessionStorage,
  local: localStorage,
});

/** Remember-connection preference; default ON (only an explicit
 *  uncheck, stored as "0", opts out). */
export function loadRememberPref(
  storage: Getter = localStorage,
): boolean {
  try {
    return storage.getItem(REMEMBER_KEY) !== "0";
  } catch {
    return true;
  }
}

/** Stored token from either storage: remembered (localStorage)
 *  first, then the tab's session copy. */
export function loadStoredToken(
  storages: TokenStorages = browserStorages(),
): string {
  try {
    return storages.local.getItem(TOKEN_KEY)
      ?? storages.session.getItem(TOKEN_KEY) ?? "";
  } catch {
    return "";
  }
}

/** Persist after a successful connect, per the remember choice.
 *  Always writes the session copy (same-tab reload); writes the
 *  local copy only when remembered, and removes any stale local
 *  copy when not. */
export function persistToken(
  token: string,
  remember: boolean,
  storages: TokenStorages = browserStorages(),
): void {
  try {
    storages.session.setItem(TOKEN_KEY, token);
    storages.local.setItem(REMEMBER_KEY, remember ? "1" : "0");
    if (remember) storages.local.setItem(TOKEN_KEY, token);
    else storages.local.removeItem(TOKEN_KEY);
  } catch { /* private mode: connection applies for the session */ }
}

/** Forget the remembered token (explicit Disconnect); the tab's
 *  session copy and the remember preference stay. */
export function forgetRememberedToken(
  storages: TokenStorages = browserStorages(),
): void {
  try {
    storages.local.removeItem(TOKEN_KEY);
  } catch { /* private mode */ }
}

/** Clear every stored copy (401: the token is wrong/stale). */
export function clearStoredToken(
  storages: TokenStorages = browserStorages(),
): void {
  try {
    storages.local.removeItem(TOKEN_KEY);
    storages.session.removeItem(TOKEN_KEY);
  } catch { /* private mode */ }
}

export function loadSelection(
  conversationId: string,
  storage: Getter = localStorage,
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

/** Whether a selection was ever saved for this conversation
 *  (distinguishes "inherit current" from "saved, keep it"). */
export function hasSavedSelection(
  conversationId: string,
  storage: Getter = localStorage,
): boolean {
  try {
    return storage.getItem(selectionKey(conversationId)) != null;
  } catch {
    return false;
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

/**
 * Resolve the selection to apply on connect: the conversation's
 * saved profile/workspace validated against the server's lists,
 * then the current UI values, then the server-bound workspace /
 * first profile. `persist` is the selection safe to write back,
 * or null when writing would clobber a saved selection that is
 * merely invalid on THIS server (e.g. connecting to a different
 * server where the profile/workspace do not exist) — the UI
 * falls back for the session, the stored selection survives for
 * the server it belongs to.
 */
export function resolveRestoredSelection(input: {
  saved: ConversationSelection;
  currentProfileId: string;
  currentWorkspaceId: string;
  profileIds: string[];
  workspaceIds: string[];
  boundWorkspaceId?: string;
}): { profileId?: string; workspaceId: string;
  persist: ConversationSelection | null } {
  const { saved } = input;
  const profileId = [saved.profileId, input.currentProfileId]
    .find((id) => id && input.profileIds.includes(id))
    ?? input.profileIds[0];
  // A saved empty workspaceId is an explicit "(none)": keep it
  // instead of resurrecting the server-bound workspace.
  const workspaceId = saved.workspaceId === ""
    ? ""
    : [saved.workspaceId, input.boundWorkspaceId,
        input.currentWorkspaceId]
        .find((id) => id && input.workspaceIds.includes(id)) ?? "";
  const savedProfileClobbered = !!saved.profileId
    && saved.profileId !== profileId;
  const savedWorkspaceClobbered = !!saved.workspaceId
    && saved.workspaceId !== workspaceId;
  return {
    profileId,
    workspaceId,
    persist: profileId && !savedProfileClobbered
      && !savedWorkspaceClobbered
      ? { profileId, workspaceId }
      : null,
  };
}

/** Auto-connect on load only when a token is already present
 *  (remembered localStorage, tab sessionStorage, or host prop)
 *  and the user has not explicitly disconnected since. */
export function shouldAutoConnect(input: {
  token: string;
  autoConnectPref: string | null;
}): boolean {
  return !!input.token.trim() && input.autoConnectPref !== "0";
}
