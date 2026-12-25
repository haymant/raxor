import { describe, expect, it } from "vitest";
import {
  buildDraftPayload, buildResolutionsPayload, builtinHandlers,
  conflictKind, conflictSideLabel, diffSummary, draftStub,
  filterHandlers, formatHandlerError, formatJson,
  groupHandlersByNamespace, handlerMetaLine, handlerNamespaces,
  handlerPinLabel, isLocalHandler, isLocalRepo, isScriptHandlerKey,
  localRepo, mergeDisabledReason, missingResolutions,
  parseMergeConflicts, permissionsSummary, pushDisabledReason,
  repoDisplayPath, repoGitStatusLine, repoOptionLabel, repoRemoteUrl,
  resolutionChoices, scriptHandlers, sortReposLocalFirst,
  shortCommit, unwrapItem, validateDraft, type DraftForm,
  type HandlerRepo, type HandlerSummary, type MergeConflict,
} from "./handlers.js";

const script: HandlerSummary = {
  handler_key: "finance.news.summarize",
  namespace: "finance.news",
  name: "summarize",
  description: "Summarize a news article",
  language: "python",
  version: "1.2.0",
  effect_class: "external_non_idempotent",
  mutating: false,
  repo_id: "repo-1",
  repo_name: "handlers",
  commit_sha: "abcdef1234567890",
  permissions: { network: true, workspace: "none", env: ["NEWS_KEY"] },
  tags: ["news"],
};
const builtin: HandlerSummary = {
  handler_key: "builtin.map",
  effect_class: "pure",
  mutating: false,
};

describe("handler registry helpers", () => {
  it("classifies script vs builtin handler keys", () => {
    expect(isScriptHandlerKey("finance.news.summarize")).toBe(true);
    expect(isScriptHandlerKey("builtin.map")).toBe(false);
    expect(isScriptHandlerKey("raxor.agent")).toBe(false);
    expect(isScriptHandlerKey("nodot")).toBe(false);
    expect(isScriptHandlerKey(undefined)).toBe(false);
    expect(builtinHandlers([script, builtin])).toEqual([builtin]);
    expect(scriptHandlers([script, builtin])).toEqual([script]);
  });

  it("groups by namespace, sorted, deriving namespace from the key", () => {
    const groups = groupHandlersByNamespace([
      script,
      { handler_key: "finance.price.fetch", repo_id: "repo-1" },
      { handler_key: "finance.news.classify", repo_id: "repo-1" },
    ]);
    expect(groups.map((g) => g.namespace))
      .toEqual(["finance.news", "finance.price"]);
    expect(groups[0].items.map((h) => h.handler_key)).toEqual([
      "finance.news.classify", "finance.news.summarize",
    ]);
    expect(handlerNamespaces([script, builtin]))
      .toEqual(["builtin", "finance.news"]);
  });

  it("filters by search words and namespace", () => {
    const items = [script, builtin];
    expect(filterHandlers(items, "summarize news", ""))
      .toEqual([script]);
    expect(filterHandlers(items, "python", "")).toEqual([script]);
    expect(filterHandlers(items, "", "builtin")).toEqual([builtin]);
    expect(filterHandlers(items, "missing", "")).toEqual([]);
    expect(filterHandlers(items, "", "")).toHaveLength(2);
  });

  it("summarizes a pending diff", () => {
    const summary = diffSummary({
      added: [script],
      changed: [{ handler_key: "a.b", before: script, after: script }],
      removed: [builtin, builtin],
      unchanged_count: 3,
    });
    expect(summary).toEqual({
      added: 1, changed: 1, removed: 2, unchanged: 3,
      text: "1 added · 1 changed · 2 removed · 3 unchanged",
    });
    expect(diffSummary(null).text)
      .toBe("0 added · 0 changed · 0 removed · 0 unchanged");
  });

  it("summarizes permissions in object and array shapes", () => {
    expect(permissionsSummary(script.permissions))
      .toBe("network · env: NEWS_KEY");
    expect(permissionsSummary({ workspace: "read" }))
      .toBe("workspace: read");
    expect(permissionsSummary({ workspace: "write", network: true }))
      .toBe("network · workspace: write");
    expect(permissionsSummary({ workspace: "none" })).toBe("none");
    expect(permissionsSummary({ network: false, env: [] })).toBe("none");
    expect(permissionsSummary(["network"])).toBe("network");
    expect(permissionsSummary(null)).toBe("none");
    expect(handlerMetaLine(script)).toContain("python · v1.2.0");
    expect(handlerMetaLine(script)).toContain("non-mutating");
  });

  it("shortens commits and pin labels", () => {
    expect(shortCommit("abcdef123456")).toBe("abcdef1");
    expect(shortCommit(null)).toBe("—");
    expect(handlerPinLabel("abcdef123456")).toBe("abcdef1");
    expect(handlerPinLabel({ commit_sha: "abcdef123456" })).toBe("abcdef1");
    expect(handlerPinLabel({ commit: "abcdef123456" })).toBe("abcdef1");
    expect(handlerPinLabel(null)).toBeNull();
    expect(handlerPinLabel({})).toBeNull();
  });

  it("unwraps repo/draft responses and formats JSON", () => {
    expect(unwrapItem({ id: "r1" })).toEqual({ id: "r1" });
    expect(unwrapItem({ repo: { id: "r1" } })).toEqual({ id: "r1" });
    expect(unwrapItem({ branch: "draft/x" })).toEqual({ branch: "draft/x" });
    expect(unwrapItem(null)).toBeNull();
    expect(formatJson('{"type":"object"}')).toContain('"type": "object"');
    expect(formatJson(undefined)).toBe("—");
  });

  it("surfaces the local registry first and tolerates its absence", () => {
    // Backend shape: `local: true` (not is_local), id "local".
    const local: HandlerRepo = {
      id: "local", name: "Local registry", local: true,
      local_path: "/lake/handlers-repo",
      source: "/lake/handlers-repo",
      remote_url: "https://example.invalid/handlers.git",
      ahead: 0, behind: 0, dirty: false, conflict: false,
      remote_empty: false, unrelated: false,
    };
    const remote = { id: "r1", name: "Team handlers", source: "https://x/y.git" };
    expect(isLocalRepo(local)).toBe(true);
    expect(isLocalRepo({ id: "local" })).toBe(true);
    expect(isLocalRepo({ id: "other", local: true })).toBe(true);
    expect(isLocalRepo({ id: "other", is_local: true })).toBe(true);
    expect(isLocalRepo({ id: "other", local: false })).toBe(false);
    expect(isLocalRepo(remote)).toBe(false);
    expect(isLocalHandler({ handler_key: "a.b", repo_id: "local" }))
      .toBe(true);
    expect(isLocalHandler(script)).toBe(false);
    expect(localRepo([remote, local])).toEqual(local);
    expect(localRepo([remote])).toBeNull();
    expect(sortReposLocalFirst([remote, local]).map((r) => r.id))
      .toEqual(["local", "r1"]);
    expect(repoDisplayPath(local)).toBe("/lake/handlers-repo");
    expect(repoDisplayPath({ id: "l2", is_local: true, source: "/lake/x" }))
      .toBe("/lake/x");
    expect(repoDisplayPath(remote)).toBeNull();
    expect(repoRemoteUrl(local)).toBe("https://example.invalid/handlers.git");
    expect(repoRemoteUrl({ id: "l3", remote: "git@x:y.git" }))
      .toBe("git@x:y.git");
    expect(repoRemoteUrl(remote)).toBe("");
    expect(repoOptionLabel(local)).toBe("Local registry (local)");
    expect(repoOptionLabel(remote)).toBe("Team handlers");
  });

  it("stubs read the stdin envelope and write stdout JSON", () => {
    expect(draftStub("python", "finance", "sum"))
      .toContain("json.load(sys.stdin)");
    expect(draftStub("python")).toContain('envelope.get("input", {})');
    expect(draftStub("python")).toContain("json.dump");
    expect(draftStub("typescript")).toContain("process.stdin");
    expect(draftStub("typescript")).toContain("envelope.input");
    expect(draftStub("typescript")).toContain("JSON.stringify(output)");
    expect(draftStub("bash")).toContain('envelope="$(cat)"');
    expect(draftStub("bash", "finance", "sum")).toContain("finance.sum");
  });

  it("validates and builds a draft payload", () => {
    const form: DraftForm = {
      repoId: "local", namespace: "finance.news", name: "summarize",
      language: "python", version: "0.1.0", description: "Summarize",
      effectClass: "external_non_idempotent", mutating: false,
      network: true, workspace: "read", env: "NEWS_KEY, OTHER",
      source: draftStub("python"),
      inputSchema: '{"type":"object"}',
      outputSchema: '{"type":"object","properties":{"ok":{"type":"boolean"}}}',
      tags: "news, finance",
    };
    expect(validateDraft(form)).toEqual([]);
    expect(buildDraftPayload(form)).toEqual({
      namespace: "finance.news",
      name: "summarize",
      language: "python",
      version: "0.1.0",
      description: "Summarize",
      source: form.source,
      effect_class: "external_non_idempotent",
      mutating: false,
      permissions: {
        network: true, workspace: "read", env: ["NEWS_KEY", "OTHER"],
      },
      input_schema: { type: "object" },
      output_schema: {
        type: "object", properties: { ok: { type: "boolean" } },
      },
      tags: ["news", "finance"],
    });
    // Defaults: pure + workspace none (the draft form's initial state).
    const defaults = buildDraftPayload({
      ...form, effectClass: "pure", workspace: "none",
    });
    expect(defaults.effect_class).toBe("pure");
    expect(defaults.permissions).toMatchObject({ workspace: "none" });
    const bad = validateDraft({
      ...form, repoId: "", namespace: "Finance..News", name: "two words",
      source: " ", inputSchema: "[1]", outputSchema: "{nope",
      effectClass: "readonly" as DraftForm["effectClass"],
      workspace: true as unknown as DraftForm["workspace"],
    });
    expect(bad).toHaveLength(8);
  });

  it("summarizes git status and gates push/merge", () => {
    const base: HandlerRepo = {
      id: "local", local: true,
      remote_url: "https://example.invalid/handlers.git",
      ahead: 2, behind: 0, dirty: false, conflict: false,
      remote_empty: false, unrelated: false,
    };
    expect(repoGitStatusLine(base)).toBe("ahead 2 · behind 0 · clean");
    expect(repoGitStatusLine({
      ...base, ahead: null, behind: null, dirty: true,
      remote_empty: true, unrelated: true, conflict: true,
    })).toBe("ahead — · behind — · dirty (uncommitted changes)"
      + " · remote empty · unrelated histories"
      + " · merge conflict in progress");
    expect(pushDisabledReason(base)).toBeNull();
    expect(mergeDisabledReason(base)).toBeNull();
    expect(pushDisabledReason({ ...base, remote_url: null }))
      .toContain("Set a remote");
    expect(mergeDisabledReason({ ...base, remote_url: null }))
      .toContain("Set a remote");
    expect(pushDisabledReason({ ...base, dirty: true }))
      .toContain("Commit local changes");
    expect(mergeDisabledReason({ ...base, dirty: true }))
      .toContain("Commit local changes");
    expect(pushDisabledReason({ ...base, behind: 1 }))
      .toContain("never forced");
    expect(mergeDisabledReason({ ...base, behind: 1 })).toBeNull();
    expect(pushDisabledReason({ ...base, conflict: true }))
      .toContain("Resolve or abort");
    // Re-running merge during a conflict re-reports the conflicts.
    expect(mergeDisabledReason({ ...base, conflict: true, dirty: true }))
      .toBeNull();
    expect(mergeDisabledReason({ ...base, remote_empty: true }))
      .toContain("push first");
    expect(pushDisabledReason({ ...base, remote_empty: true })).toBeNull();
  });

  it("parses merge conflicts and builds resolutions", () => {
    const handlerConflict: MergeConflict = {
      path: "handlers/com.example/text/word-count",
      handler_key: "com.example.text.word_count",
      kind: "handler",
      local: { version: "1.1.0", hash: "abcdef1234567890", language: "python" },
      remote: { version: "1.0.1", hash: "123456abcdef7890", language: "python" },
    };
    const fileConflict: MergeConflict = {
      path: "README.md", handler_key: null, kind: "file",
      local: { present: true }, remote: { present: true },
    };
    const body = {
      status: "conflict", merged: false,
      conflicts: [handlerConflict, fileConflict, { path: "" }, null],
    };
    expect(parseMergeConflicts(body))
      .toEqual([handlerConflict, fileConflict]);
    expect(parseMergeConflicts({ status: "up_to_date" })).toBeNull();
    expect(parseMergeConflicts({ error: "dirty" })).toBeNull();
    expect(parseMergeConflicts(null)).toBeNull();
    expect(conflictKind(handlerConflict)).toBe("handler");
    expect(conflictKind({ path: "x", handler_key: "a.b" })).toBe("handler");
    expect(conflictKind({ path: "README.md" })).toBe("file");
    expect(resolutionChoices(handlerConflict))
      .toEqual(["local", "remote", "both"]);
    expect(resolutionChoices(fileConflict)).toEqual(["local", "remote"]);
    expect(conflictSideLabel(handlerConflict.local))
      .toBe("v1.1.0 · python · hash abcdef123456…");
    expect(conflictSideLabel(null)).toBe("absent");
    expect(conflictSideLabel({ present: false })).toBe("absent");
    expect(conflictSideLabel({ invalid: true }))
      .toBe("invalid handler spec");

    const conflicts = [handlerConflict, fileConflict];
    expect(missingResolutions(conflicts, {}))
      .toEqual([handlerConflict.path, "README.md"]);
    // "both" is invalid for a file conflict.
    expect(missingResolutions(conflicts, {
      [handlerConflict.path]: "both", "README.md": "both",
    })).toEqual(["README.md"]);
    expect(buildResolutionsPayload(conflicts, {
      [handlerConflict.path]: "both",
      "README.md": "remote",
      "unrelated/path": "local",
    })).toEqual({
      resolutions: {
        [handlerConflict.path]: "both",
        "README.md": "remote",
      },
    });
    expect(formatHandlerError(
      { missing_resolutions: ["README.md"] }, "fallback"))
      .toContain("README.md");
    expect(formatHandlerError(body, "fallback"))
      .toContain("Merge conflict");
    expect(formatHandlerError({ error: "boom" }, "fallback"))
      .toBe("boom");
  });
});
