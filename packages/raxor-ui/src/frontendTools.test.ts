import { describe, expect, it } from "vitest";
import { frontendToolNameError } from "./frontendTools";

const tool = (name: string) => ({
  name, description: "d", handler: () => ({}),
});

describe("C2 frontend tool registration names", () => {
  it("valid unique names pass", () => {
    expect(frontendToolNameError(undefined)).toBeNull();
    expect(frontendToolNameError([tool("get_host_value"), tool("set-host")]))
      .toBeNull();
  });
  it("invalid or duplicate names are reported", () => {
    expect(frontendToolNameError([tool("9bad")])).toContain("invalid");
    expect(frontendToolNameError([tool("ok"), tool("ok")]))
      .toContain("duplicate");
  });
});
