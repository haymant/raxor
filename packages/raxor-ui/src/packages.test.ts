import { describe, expect, it } from "vitest";
import {
  capabilitySummary, grantLabel, parseBundleText, previewSummary,
  provenanceSummary, toggleGrant,
} from "./packages.js";

describe("RSI R5 package summaries", () => {
  it("grant labels explain every grant kind", () => {
    expect(grantLabel("network")).toContain("network");
    expect(grantLabel("workspace:write")).toContain("write");
    expect(grantLabel("effect:external_non_idempotent"))
      .toContain("external non idempotent");
    expect(grantLabel("env:API_KEY")).toContain("API_KEY");
    expect(grantLabel("secret_ref:token")).toContain("token");
    expect(grantLabel("agent_task")).toContain("agent");
  });

  it("capability summary covers declared reach", () => {
    const text = capabilitySummary({
      effect_classes: ["local_idempotent"], network: true,
      workspace: "write", env: ["FOO"], mutating: true,
      agent_task: false, secret_refs: [],
    });
    expect(text).toContain("network egress");
    expect(text).toContain("write workspace");
    expect(text).toContain("FOO");
    expect(capabilitySummary({
      effect_classes: [], network: false, workspace: "none",
      env: [], mutating: false, agent_task: false, secret_refs: [],
    })).toContain("pure data");
  });

  it("preview summary flags unsigned and invalid signatures", () => {
    const base = {
      name: "com.example.x", version: "1.0.0", relation: "new",
      content_counts: { templates: 1, handlers: 1, skills: 0, prompts: 1 },
    };
    expect(previewSummary({ ...base, signature_status: "unsigned" }))
      .toContain("UNSIGNED");
    expect(previewSummary({ ...base, signature_status: "invalid" }))
      .toContain("SIGNATURE INVALID");
    const valid = previewSummary({
      ...base, signature_status: "valid", signer: "alice",
      signer_fingerprint: "abcd", signer_trust: "unknown_signer",
    });
    expect(valid).toContain("alice");
    expect(valid).toContain("unknown signer");
  });

  it("provenance summary carries digest, signer, grants", () => {
    const text = provenanceSummary({
      name: "com.example.x", version: "2.0.0", status: "installed",
      digest: "0123456789abcdef00",
      granted_capabilities: ["effect:pure", "network"],
      provenance: {
        signer: "alice", signer_fingerprint: "abcd",
        signature_status: "valid",
      },
    });
    expect(text).toContain("com.example.x 2.0.0");
    expect(text).toContain("0123456789ab");
    expect(text).toContain("alice");
    expect(text).toContain("network");
  });

  it("grant toggling and bundle parsing", () => {
    expect(toggleGrant(["network"], "network")).toEqual([]);
    expect(toggleGrant([], "network")).toEqual(["network"]);
    expect(parseBundleText('{"schema":"raxor.package.v1"}').schema)
      .toBe("raxor.package.v1");
    expect(parseBundleText('{"bundle":{"schema":"x"}}').schema).toBe("x");
  });
});
