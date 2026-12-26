import { describe, expect, it } from "vitest";
import {
  publishedSlashWorkflows, slashWorkflowDescription,
  slashWorkflowInsertText, slashWorkflowLabel,
  type SlashWorkflowTemplate,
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
