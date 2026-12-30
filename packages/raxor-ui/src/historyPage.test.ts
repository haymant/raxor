import { describe, expect, it } from "vitest";
import {
  buildHistoryItems, convertHistoryRows, mergeHistoryRows,
  partCharCount, threadCharCount,
} from "./historyPage";

const row = (i: number, extra: any = {}) => ({
  id: `m${i}`,
  role: i % 2 ? "user" : "assistant",
  sequence: i,
  created_at: `2026-12-28T00:00:${String(i).padStart(2, "0")}Z`,
  content_json: { text: `message ${i}` },
  parts_json: [{ type: "text", text: `message ${i}` }],
  branch_id: "main",
  parent_message_id: i > 1 ? `m${i - 1}` : null,
  ...extra,
});

describe("server-paginated history (client merge/convert)", () => {
  it("merge dedupes page-boundary repeats and sorts chronologically", () => {
    const loaded = [row(31), row(32), row(33)];
    const older = [row(29), row(30), row(31)];
    expect(mergeHistoryRows(older, loaded).map((r) => r.id))
      .toEqual(["m29", "m30", "m31", "m32", "m33"]);
  });

  it("convert drops acp spec-sheet parts and empty rows, keeps tool parts", () => {
    const rows = [
      row(1),
      row(2, { parts_json: [
        { type: "tool-call", toolCallId: "t1", toolName: "bash",
          args: { command: "ls" }, result: "ok" },
        { type: "data", name: "acp.session_update", data: {} },
        { type: "text", text: "done" },
      ] }),
      row(3, { content_json: { text: "" }, parts_json: [] }),
    ];
    const { messages, keptRows } = convertHistoryRows(
      rows, new Map(), new Map());
    expect(messages.map((m: any) => m.id)).toEqual(["m1", "m2"]);
    expect(keptRows.map((r) => r.id)).toEqual(["m1", "m2"]);
    expect(messages[1].content.map((p: any) => p.type))
      .toEqual(["tool-call", "text"]);
    // thread.import does not normalize: assistant status required.
    expect(messages[1].status).toEqual(
      { type: "complete", reason: "stop" });
  });

  it("window root: parent in unloaded page roots, never chains to sibling", () => {
    // Loaded window starts mid-branch: m10's parent m9 is not
    // loaded; m9x is a sibling-branch row inside the window.
    const rows = [
      row(9, { id: "m9x", parent_message_id: "m8", branch_id: "b1" }),
      row(10, { parent_message_id: "m9" }),
      row(11, { parent_message_id: "m10" }),
    ];
    const { items, headId } = buildHistoryItems(
      rows, new Map(), new Map(), {});
    const parent = new Map(items.map((i) => [i.message.id, i.parentId]));
    expect(parent.get("m10")).toBeNull();
    expect(parent.get("m11")).toBe("m10");
    expect(headId).toBe("m11");
  });

  it("live items survive an older-page merge; persisted dupes drop", () => {
    const rows = [row(1), row(2)];
    const live = [
      { message: { id: "m2", role: "assistant", content: [] },
        parentId: "m1" },
      { message: { id: "live1", role: "assistant",
          content: [{ type: "text", text: "streaming" }] },
        parentId: "m2" },
    ];
    const { items, headId } = buildHistoryItems(
      rows, new Map(), new Map(), { liveItems: live, headId: "live1" });
    expect(items.map((i) => i.message.id)).toEqual(["m1", "m2", "live1"]);
    expect(headId).toBe("live1");
  });

  it("active head inside the page wins over newest row", () => {
    const { headId } = buildHistoryItems(
      [row(1), row(2), row(3)], new Map(), new Map(),
      { activeHeadId: "m2" });
    expect(headId).toBe("m2");
  });

  it("thread char count caches per part object", () => {
    const part = { type: "tool-call", argsText: "abc",
      result: { out: "hello" } };
    const first = partCharCount(part);
    expect(first).toBe(3 + JSON.stringify({ out: "hello" }).length);
    // Same object: cached (mutating result does not recount —
    // settled parts are immutable in the runtime).
    (part as any).result = "x".repeat(1000);
    expect(partCharCount(part)).toBe(first);
    expect(threadCharCount(
      [{ content: [{ type: "text", text: "abcd" }] }], "xy")).toBe(6);
  });
});

describe("summary-first history rows", () => {
  it("elapsed + branch mode ride the row (server JOIN), no runs fetch", () => {
    const { messages } = convertHistoryRows([
      row(2, {
        run_id: "run1",
        run_started_at: "2026-12-29T00:00:00Z",
        run_completed_at: "2026-12-29T00:01:30Z",
        run_branch_session_mode: "fork",
        content_json: { text: "" },
        parts_json: [
          { type: "tool-call", toolCallId: "t1", toolName: "bash",
            args: { kind: "execute", input: { command: "ls" } },
            status: { type: "complete" }, _rx_stub: true },
          { type: "text", text: "done" },
        ],
      }),
    ], new Map(), new Map());
    expect(messages[0].metadata.custom.elapsedMs).toBe(90_000);
    expect(messages[0].metadata.custom.branchSessionMode).toBe("fork");
    expect(messages[0].content[0].result).toBeUndefined();
  });
});
