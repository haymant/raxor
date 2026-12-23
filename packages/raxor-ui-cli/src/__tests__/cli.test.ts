import { describe, expect, it } from "vitest";
import { parseArgs, releaseAsset } from "../cli";

describe("cli", () => {
  it("parses options", () => {
    const o = parseArgs(["--port", "9000", "--no-open", "--lake", "/tmp/x"]);
    expect(o.port).toBe(9000);
    expect(o.open).toBe(false);
    expect(o.lakeDir).toBe("/tmp/x");
  });
  it("rejects bad port and unknown args", () => {
    expect(() => parseArgs(["--port", "0"])).toThrow();
    expect(() => parseArgs(["--nope"])).toThrow();
  });
  it("release asset name", () => {
    expect(releaseAsset()).toMatch(/^raxor-server-(macos|linux|windows)-(arm64|x64)/);
  });
});
