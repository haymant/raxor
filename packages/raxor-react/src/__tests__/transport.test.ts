import { describe, expect, it, vi, afterEach } from "vitest";
import { RaxorHttpAgent } from "../transport";

const sse = [
  'data: {"type":"RUN_STARTED","threadId":"t1","runId":"r1"}',
  "",
  'data: {"type":"RUN_FINISHED","threadId":"t1","runId":"r1","outcome":{"type":"success"}}',
  "",
].join("\n");

afterEach(() => vi.unstubAllGlobals());

describe("RaxorHttpAgent.runAgent forwardedProps", () => {
  it("injects defaults, caller wins, profile switch applies", async () => {
    const bodies: any[] = [];
    vi.stubGlobal("fetch", async (_url: string, init: RequestInit) => {
      bodies.push(JSON.parse(init.body as string));
      return new Response(sse, {
        headers: { "content-type": "text/event-stream" },
      });
    });
    const agent = new RaxorHttpAgent({
      url: "http://127.0.0.1:8787/ag-ui",
      getAccessToken: () => "rx_test",
      threadId: "t1",
      conversationId: "conv-1",
      profileId: "default",
    });
    agent.addMessage({ id: "m1", role: "user", content: "hi" } as any);
    await agent.runAgent();
    expect(bodies[0].forwardedProps).toMatchObject({
      conversationId: "conv-1",
      profileId: "default",
    });

    agent.setProfileId("copilot");
    await agent.runAgent({ forwardedProps: { profileId: "caller-wins" } } as any);
    expect(bodies[1].forwardedProps.profileId).toBe("caller-wins");
    expect(bodies[1].forwardedProps.conversationId).toBe("conv-1");

    await agent.runAgent();
    expect(bodies[2].forwardedProps.profileId).toBe("copilot");
  });
});
