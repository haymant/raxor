import { describe, expect, it } from "vitest";
import {
  branchHeadId, branchParents, branchPathIds, branchSessionLabel,
} from "./branches";

const rows = [
  { id: "u1", role: "user", sequence: 1, branch_id: "main" },
  { id: "a1", role: "assistant", sequence: 2, parent_message_id: "u1", branch_id: "main" },
  { id: "u2", role: "user", sequence: 3, parent_message_id: "a1", branch_id: "main" },
  { id: "a2", role: "assistant", sequence: 4, parent_message_id: "u2", branch_id: "main" },
  // Edit of u2 forks: parent a1, new branch, original retained.
  { id: "u2e", role: "user", sequence: 5, parent_message_id: "a1", branch_id: "b1", edited_from_message_id: "u2" },
  { id: "a2e", role: "assistant", sequence: 6, parent_message_id: "u2e", branch_id: "b1" },
];

describe("C1 branch history tree", () => {
  it("parents: fork sibling shares the original's parent", () => {
    const parents = branchParents(rows);
    expect(parents.get("u1")).toBeNull();
    expect(parents.get("u2")).toBe("a1");
    expect(parents.get("u2e")).toBe("a1");
    expect(parents.get("a2e")).toBe("u2e");
  });

  it("both branches are navigable paths from their heads", () => {
    expect(branchPathIds(rows, "a2")).toEqual(["u1", "a1", "u2", "a2"]);
    expect(branchPathIds(rows, "a2e")).toEqual(["u1", "a1", "u2e", "a2e"]);
  });

  it("head: persisted active head wins, else newest row", () => {
    expect(branchHeadId(rows, "a2")).toBe("a2");
    expect(branchHeadId(rows, "missing")).toBe("a2e");
    expect(branchHeadId(rows, null)).toBe("a2e");
    expect(branchHeadId([], null)).toBeNull();
  });

  it("legacy linear rows chain by sequence; fork root stays root", () => {
    const legacy = [
      { id: "u1", role: "user", sequence: 1 },
      { id: "a1", role: "assistant", sequence: 2 },
      { id: "u1e", role: "user", sequence: 3, branch_id: "b1", edited_from_message_id: "u1" },
    ];
    const parents = branchParents(legacy);
    expect(parents.get("a1")).toBe("u1");
    expect(parents.get("u1e")).toBeNull();
    const wf = branchParents([
      { id: "wu", role: "user", sequence: 1 },
      { id: "wa", role: "assistant", sequence: 2 },
      { id: "agent", role: "assistant", sequence: 3,
        branch_id: "workflow:run1" },
    ]);
    expect(wf.get("agent")).toBe("wa");
  });

  it("newest-first API order does not invert the tree", () => {
    const desc = [...rows].reverse();
    const parents = branchParents(desc);
    expect(parents.get("u1")).toBeNull();
    expect(parents.get("u2e")).toBe("a1");
    expect(branchHeadId(desc, null)).toBe("a2e");
    expect(branchHeadId(desc, "bogus-optimistic-id")).toBe("a2e");
    // Retry siblings + legacy null parents, descending.
    const retry = [
      { id: "a2", role: "assistant", sequence: 3, parent_message_id: "u1" },
      { id: "a1", role: "assistant", sequence: 2, parent_message_id: "u1" },
      { id: "u1", role: "user", sequence: 1 },
    ];
    expect(branchParents(retry).get("u1")).toBeNull();
    expect(branchPathIds(retry, "a1")).toEqual(["u1", "a1"]);
  });

  it("session labels are honest about seed/resume fidelity", () => {
    expect(branchSessionLabel("seeded-history")).toContain("summary");
    expect(branchSessionLabel("resumed")).toContain("may include the original");
    expect(branchSessionLabel(null)).toBeNull();
  });
});
