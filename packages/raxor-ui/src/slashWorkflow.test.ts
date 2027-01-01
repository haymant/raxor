import { describe, expect, it } from "vitest";
import {
  inferPromptParams, publishedSlashWorkflows, slashParamsPreview,
  slashWorkflowDescription, slashWorkflowInsertText,
  slashWorkflowLabel, type SlashWorkflowTemplate,
} from "./slashWorkflow";

const seeded: SlashWorkflowTemplate = {
  id: "latest-file-first-row",
  name: "Latest file · first row",
  latest_published_revision: {
    id: "latest-file-first-row-rev1",
    revision: 1,
    definition_json: {
      params: [
        { name: "directory", type: "string", required: false, default: "." },
        { name: "recursive", type: "boolean", required: false, default: false },
      ],
    },
  },
};

const greet: SlashWorkflowTemplate = {
  id: "greet",
  name: "Greet",
  latest_published_revision: {
    id: "greet-rev2",
    revision: 2,
    definition_json: {
      params: [
        { name: "prompt", type: "string", required: true },
        { name: "count", type: "integer", required: true },
        { name: "key", type: "secret_ref", required: true },
        { name: "style", type: "string", required: false, default: "warm" },
      ],
    },
  },
};

describe("slash workflow menu helpers", () => {
  it("keeps only published templates, sorted by name", () => {
    const draft: SlashWorkflowTemplate = {
      id: "draft", name: "Draft", latest_published_revision: null,
    };
    expect(publishedSlashWorkflows([seeded, draft, greet])
      .map((t) => t.name)).toEqual(["Greet", "Latest file · first row"]);
  });

  it("labels and describes with revision + params hint", () => {
    expect(slashWorkflowLabel(seeded)).toBe("r[Latest file · first row]");
    expect(slashWorkflowDescription(seeded)).toBe(
      'workflow rev 1 · params: directory (string, default "."), ' +
      "recursive (boolean, default false)");
    expect(slashWorkflowDescription(greet)).toContain("count (integer, required)");
  });

  it("inserts placeholders for required params only", () => {
    // All seeded params have defaults: no parentheses, free text next.
    expect(slashWorkflowInsertText(seeded))
      .toBe("/r[Latest file · first row] ");
    // Required prompt binds from free text; secret_ref gets the
    // JSON reference placeholder, never a plaintext slot.
    expect(slashWorkflowInsertText(greet))
      .toBe('/r[Greet](count=, key={"secret_ref":""}) ');
  });

  it("escapes brackets in names", () => {
    const odd: SlashWorkflowTemplate = {
      ...greet,
      name: "Odd ] name",
      latest_published_revision: {
        id: "x", revision: 1, definition_json: { params: [] },
      },
    };
    expect(slashWorkflowInsertText(odd)).toBe("/r[Odd \\] name] ");
    expect(slashWorkflowDescription(odd)).toBe("workflow rev 1 · no parameters");
  });
});

describe("archived + owner-copy slash filtering", () => {
  it("hides archived; owner copy shadows the system template", () => {
    const system: SlashWorkflowTemplate = {
      ...seeded, owner_id: "system",
    };
    const copy: SlashWorkflowTemplate = {
      ...seeded, id: "my-copy", owner_id: "owner-1",
      latest_published_revision: {
        id: "my-copy-rev3", revision: 3,
        definition_json: { params: [] },
      },
    };
    const archived: SlashWorkflowTemplate = {
      ...greet, owner_id: "owner-1",
      archived_at: "2026-12-26T00:00:00Z",
    };
    // System alone is listed; with an owner copy only the copy is.
    expect(publishedSlashWorkflows([system]).map((t) => t.id))
      .toEqual(["latest-file-first-row"]);
    expect(publishedSlashWorkflows([system, copy, archived])
      .map((t) => t.id)).toEqual(["my-copy"]);
    expect(slashWorkflowDescription(copy)).toContain("rev 3 · yours");
    expect(slashWorkflowDescription(system)).toContain("· system");
  });
});

const nip: SlashWorkflowTemplate = {
  id: "nip", name: "nip-video-maker", owner_id: "owner-1",
  latest_published_revision: { id: "r1", revision: 1, definition_json: {
    params: [
      { name: "prompt", type: "string", default: "" },
      { name: "topics", type: "array", default: ["investment"] },
      { name: "sectors", type: "array", default: [] },
      { name: "topic", type: "string", default: "investment" },
      { name: "period", type: "string", default: "1 week" },
      { name: "period_days", type: "integer", default: 7 },
      { name: "source_types", type: "array", default: ["podcast"] },
      { name: "length_minutes", type: "number", default: 7 },
      { name: "length_min_minutes", type: "number", default: 5 },
      { name: "length_max_minutes", type: "number", default: 10 },
      { name: "audience", type: "string", default: "youtube-wechat" },
      { name: "tone", type: "string", default: "cairn/professional" },
      { name: "publish", type: "boolean", default: false },
      { name: "topic_filter", type: "boolean", default: false },
    ] } },
};

describe("resolved params preview (explicit > inferred > default)", () => {
  it("defaults with no prompt", () => {
    const r = slashParamsPreview("/r[nip-video-maker] ", [nip])!;
    expect(r.params.topics).toEqual(["investment"]);
    expect(r.params.period_days).toBe(7);
    expect(r.sources.topics).toBe("default");
    expect(r.preview).toContain("explicit > inferred > default");
  });
  it("infers the documented examples", () => {
    const r = slashParamsPreview(
      "/r[nip-video-maker] AI advance past 2 days YouTube and news, 7 minutes",
      [nip])!;
    expect(r.params.topics).toEqual(["AI advance"]);
    expect(r.params.period).toBe("2 days");
    expect(r.params.source_types).toEqual(["youtube", "news"]);
    expect(r.params.length_minutes).toBe(7);
    expect(r.sources.audience).toBe("default");
    const r2 = slashParamsPreview(
      "/r[nip-video-maker] equity trading past 1 week podcast", [nip])!;
    expect(r2.params.topics).toEqual(["equity trading"]);
    expect(r2.params.source_types).toEqual(["podcast"]);
    expect(r2.sources.source_types).toBe("inferred");
  });
  it("explicit beats inferred; unknown template is null", () => {
    const r = slashParamsPreview(
      '/r[nip-video-maker](period_days=30, source_types=["podcast"]) ' +
      "AI advance past 2 days YouTube", [nip])!;
    expect(r.params.period).toBe("1 month");
    expect(r.sources.period_days).toBe("explicit");
    expect(r.params.source_types).toEqual(["podcast"]);
    expect(slashParamsPreview("/r[Nope] hi", [nip])).toBeNull();
    expect(inferPromptParams("investment past 1 month").period_days).toBe(30);
  });
});
