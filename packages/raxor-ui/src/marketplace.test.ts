import { describe, expect, it } from "vitest";
import {
  buildSourceBody, entriesQuery, entrySummary, relationLabel,
  sourceSummary, trustBadge,
} from "./marketplace.js";

describe("RSI R7 marketplace summaries", () => {
  it("entry summary carries trust, signer, digest, declared effects", () => {
    const text = entrySummary({
      name: "com.example.greet", version: "1.0.0",
      trust_label: "signed_unknown_signer",
      trust_label_text: "signed · unknown signer (verify fingerprint)",
      signer: "alice", signer_fingerprint: "abcd1234",
      digest: "0123456789abcdef00",
      declared_effects: "effect:pure, network",
      install_relation: "update_available",
      installed: { version: "0.9.0" },
      stale: true,
    });
    expect(text).toContain("com.example.greet 1.0.0");
    expect(text).toContain("unknown signer");
    expect(text).toContain("alice");
    expect(text).toContain("0123456789ab");
    expect(text).toContain("network");
    expect(text).toContain("update available");
    expect(text).toContain("STALE");
  });

  it("trust badge and relation labels", () => {
    expect(trustBadge({ trust_label_text: "UNSIGNED — install refused" }))
      .toContain("UNSIGNED");
    expect(relationLabel({ install_relation: "installed_same" }))
      .toContain("installed");
    expect(relationLabel({ install_relation: "not_installed" }))
      .toBe("not installed");
    expect(relationLabel({
      install_relation: "installed_different_digest",
    })).toContain("different digest");
  });

  it("source summary shows kind, commit, status, errors", () => {
    const text = sourceSummary({
      name: "example", kind: "git", location: "/tmp/index.git",
      commit_sha: "0123456789abcdef", status: "error",
      entry_count: 3, enabled: true, stale: true,
      last_error: "fetch failed",
    });
    expect(text).toContain("example (git)");
    expect(text).toContain("0123456789ab");
    expect(text).toContain("status error");
    expect(text).toContain("fetch failed");
  });

  it("search query and source body construction", () => {
    expect(entriesQuery({
      q: "greet", tag: "demo", trust: "signed", effect: "pure",
      installableOnly: true,
    })).toBe(
      "/marketplace/entries?q=greet&tag=demo&trust=signed" +
      "&effect=pure&installable=true");
    expect(entriesQuery({
      q: "", tag: "", trust: "", effect: "", installableOnly: false,
    })).toBe("/marketplace/entries");
    expect(buildSourceBody({
      name: "", kind: "git", location: " /tmp/i.git ", ref: "main",
      indexPath: "raxor-index.json",
    })).toEqual({
      kind: "git", location: "/tmp/i.git", refresh: true, ref: "main",
    });
    expect(buildSourceBody({
      name: "web", kind: "http",
      location: "https://example.com/i.json", ref: "ignored",
      indexPath: "custom.json",
    })).toEqual({
      kind: "http", location: "https://example.com/i.json",
      refresh: true, name: "web", index_path: "custom.json",
    });
  });
});
