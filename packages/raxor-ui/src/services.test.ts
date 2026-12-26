import { describe, expect, it } from "vitest";
import {
  buildCreateBody, canAct, serviceSummary, statusLabel,
} from "./services.js";

describe("RSI R6 service summaries", () => {
  const svc = {
    name: "web", status: "running", health_status: "healthy",
    degraded: false, source_kind: "handler",
    source: { handler_key: "demo.web" },
    handler: { handler_key: "demo.web" },
    port: 18100, pid: 4242, restart_count: 1, max_restarts: 3,
    restart_policy: "on_failure",
    allowed_actions: ["stop", "restart"],
  };

  it("summary carries status, source, port, pid, restarts", () => {
    const text = serviceSummary(svc);
    expect(text).toContain("web");
    expect(text).toContain("running");
    expect(text).toContain("demo.web");
    expect(text).toContain("127.0.0.1:18100");
    expect(text).toContain("pid 4242");
    expect(text).toContain("restarts 1/3");
  });

  it("degraded running service is labelled, not failed", () => {
    expect(statusLabel({ ...svc, degraded: true, health_status: "unhealthy" }))
      .toContain("degraded");
  });

  it("template source summary names template + transition", () => {
    const text = serviceSummary({
      ...svc, source_kind: "template",
      source: { template_name: "Web", transition_key: "serve" },
    });
    expect(text).toContain("template Web");
    expect(text).toContain("transition serve");
  });

  it("allowed actions gate buttons", () => {
    expect(canAct(svc, "stop")).toBe(true);
    expect(canAct(svc, "delete")).toBe(false);
    expect(canAct(null, "start")).toBe(false);
  });

  it("create body: handler source, auto port omitted", () => {
    const body = buildCreateBody({
      name: " web ", kind: "handler", handlerKey: " demo.web ",
      templateId: "", port: "", healthPath: "/healthz",
      restartPolicy: "on_failure", maxRestarts: "2", autoStart: true,
    });
    expect(body.name).toBe("web");
    expect(body.source).toEqual({ kind: "handler", handler_key: "demo.web" });
    expect(body.port).toBeUndefined();
    expect(body.max_restarts).toBe(2);
    expect(body.health.type).toBe("http");
  });

  it("create body: template source with explicit port", () => {
    const body = buildCreateBody({
      name: "web", kind: "template", handlerKey: "",
      templateId: "tpl-1", port: "19001", healthPath: "",
      restartPolicy: "never", maxRestarts: "0", autoStart: false,
    });
    expect(body.source).toEqual({ kind: "template", template_id: "tpl-1" });
    expect(body.port).toBe(19001);
    expect(body.health.path).toBe("/healthz");
  });
});
