import { describe, expect, it } from "vitest";
import {
  loadSelection, saveSelection, selectionKey, shouldAutoConnect,
} from "./persistence.js";

const fakeStorage = () => {
  const map = new Map<string, string>();
  return {
    map,
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => { map.set(k, v); },
  };
};

describe("per-conversation selection persistence", () => {
  it("round-trips profile + workspace per conversation", () => {
    const s = fakeStorage();
    saveSelection("conv-1", { profileId: "llm-omlx", workspaceId: "ws-1" }, s);
    saveSelection("conv-2", { profileId: "default", workspaceId: "" }, s);
    expect(loadSelection("conv-1", s))
      .toEqual({ profileId: "llm-omlx", workspaceId: "ws-1" });
    expect(loadSelection("conv-2", s))
      .toEqual({ profileId: "default", workspaceId: "" });
    expect(loadSelection("conv-3", s)).toEqual({});
    expect(s.map.has(selectionKey("conv-1"))).toBe(true);
  });

  it("tolerates corrupt stored values", () => {
    const s = fakeStorage();
    s.setItem(selectionKey("c"), "{nope");
    expect(loadSelection("c", s)).toEqual({});
    s.setItem(selectionKey("c"), JSON.stringify({ profileId: 42 }));
    expect(loadSelection("c", s)).toEqual({ workspaceId: undefined });
  });
});

describe("auto-connect preference", () => {
  it("requires a token and no explicit disconnect", () => {
    expect(shouldAutoConnect({ token: "rx_x", autoConnectPref: null }))
      .toBe(true);
    expect(shouldAutoConnect({ token: "rx_x", autoConnectPref: "1" }))
      .toBe(true);
    expect(shouldAutoConnect({ token: "rx_x", autoConnectPref: "0" }))
      .toBe(false);
    expect(shouldAutoConnect({ token: "", autoConnectPref: null }))
      .toBe(false);
    expect(shouldAutoConnect({ token: "  ", autoConnectPref: null }))
      .toBe(false);
  });
});

import {
  REMEMBER_KEY, TOKEN_KEY, clearStoredToken, forgetRememberedToken,
  hasSavedSelection, loadRememberPref, loadStoredToken, persistToken,
  resolveRestoredSelection,
} from "./persistence.js";

const fakePair = () => {
  const mk = () => {
    const map = new Map<string, string>();
    return {
      map,
      getItem: (k: string) => map.get(k) ?? null,
      setItem: (k: string, v: string) => { map.set(k, v); },
      removeItem: (k: string) => { map.delete(k); },
    };
  };
  return { session: mk(), local: mk() };
};

describe("remember-connection token storage", () => {
  it("remembered token survives a new tab (localStorage only)", () => {
    const s = fakePair();
    persistToken("rx_secret", true, s);
    expect(s.local.map.get(TOKEN_KEY)).toBe("rx_secret");
    expect(s.local.map.get(REMEMBER_KEY)).toBe("1");
    // New tab / browser restart: session storage is empty.
    const fresh = fakePair();
    fresh.local = s.local;
    expect(loadStoredToken(fresh)).toBe("rx_secret");
    expect(loadRememberPref(s.local)).toBe(true);
  });

  it("not remembered: session only, stale local copy removed", () => {
    const s = fakePair();
    persistToken("rx_secret", true, s);
    persistToken("rx_secret", false, s);
    expect(s.local.map.has(TOKEN_KEY)).toBe(false);
    expect(s.local.map.get(REMEMBER_KEY)).toBe("0");
    expect(loadStoredToken(s)).toBe("rx_secret"); // same-tab reload
    const fresh = fakePair();
    fresh.local = s.local;
    expect(loadStoredToken(fresh)).toBe(""); // new tab asks again
    expect(loadRememberPref(s.local)).toBe(false);
  });

  it("remember defaults on; disconnect forgets local, 401 clears both", () => {
    const s = fakePair();
    expect(loadRememberPref(s.local)).toBe(true);
    persistToken("rx_secret", true, s);
    forgetRememberedToken(s);
    expect(s.local.map.has(TOKEN_KEY)).toBe(false);
    expect(loadStoredToken(s)).toBe("rx_secret"); // session copy stays
    clearStoredToken(s);
    expect(loadStoredToken(s)).toBe("");
  });
});

describe("resolveRestoredSelection", () => {
  const base = {
    currentProfileId: "default", currentWorkspaceId: "",
    profileIds: ["default", "llm-omlx"], workspaceIds: ["ws-1", "ws-2"],
  };
  it("restores saved profile+workspace and persists them", () => {
    expect(resolveRestoredSelection({
      ...base, saved: { profileId: "llm-omlx", workspaceId: "ws-2" },
    })).toEqual({
      profileId: "llm-omlx", workspaceId: "ws-2",
      persist: { profileId: "llm-omlx", workspaceId: "ws-2" },
    });
  });

  it("saved selection invalid on this server: UI fallback, no clobber", () => {
    const r = resolveRestoredSelection({
      ...base, saved: { profileId: "other-server-profile",
        workspaceId: "ws-elsewhere" },
      boundWorkspaceId: "ws-1",
    });
    expect(r.profileId).toBe("default");
    expect(r.workspaceId).toBe("ws-1");
    expect(r.persist).toBeNull();
  });

  it("no saved selection: current/bound inherit and persist", () => {
    expect(resolveRestoredSelection({
      ...base, saved: {}, currentProfileId: "llm-omlx",
      boundWorkspaceId: "ws-1",
    })).toEqual({
      profileId: "llm-omlx", workspaceId: "ws-1",
      persist: { profileId: "llm-omlx", workspaceId: "ws-1" },
    });
  });

  it("explicit no-workspace saved selection is kept", () => {
    const r = resolveRestoredSelection({
      ...base, saved: { profileId: "llm-omlx", workspaceId: "" },
      boundWorkspaceId: "ws-1",
    });
    expect(r).toEqual({
      profileId: "llm-omlx", workspaceId: "",
      persist: { profileId: "llm-omlx", workspaceId: "" },
    });
  });
});

describe("hasSavedSelection", () => {
  it("distinguishes never-saved from saved", () => {
    const s = fakeStorage();
    expect(hasSavedSelection("c1", s)).toBe(false);
    saveSelection("c1", { profileId: "p", workspaceId: "" }, s);
    expect(hasSavedSelection("c1", s)).toBe(true);
  });
});
