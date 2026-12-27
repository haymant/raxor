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
