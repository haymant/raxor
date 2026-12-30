import { describe, expect, it, vi, afterEach } from "vitest";
import { RaxorHttpAgent, ReplaySseBuffer, splitSseBlocks } from "../transport";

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

  it("workflow params ride forwardedProps only when set", async () => {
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
      conversationId: "conv-1",
      profileId: "workflow-latest-file",
    });
    agent.addMessage({ id: "m1", role: "user", content: "hi" } as any);
    await agent.runAgent();
    expect(bodies[0].forwardedProps.workflowParams).toBeUndefined();

    agent.setWorkflowParams({ directory: ".", recursive: false });
    await agent.runAgent();
    expect(bodies[1].forwardedProps.workflowParams)
      .toEqual({ directory: ".", recursive: false });

    agent.setWorkflowParams(undefined);
    await agent.runAgent();
    expect(bodies[2].forwardedProps.workflowParams).toBeUndefined();
  });
});

describe("RaxorHttpAgent reattach (A1)", () => {
  it("persists active run, connectAgent rewrites runId+cursor, clears on finish", async () => {
    const store = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => void store.set(k, v),
      removeItem: (k: string) => void store.delete(k),
    });
    const bodies: any[] = [];
    const stream = [
      'id: seq:1\ndata: {"type":"RUN_STARTED","threadId":"t1","runId":"r-live"}',
      "",
      'id: seq:2\ndata: {"type":"TEXT_MESSAGE_START","messageId":"m1","role":"assistant"}',
      "",
      'id: seq:3\ndata: {"type":"TEXT_MESSAGE_CONTENT","messageId":"m1","delta":"hi"}',
      "",
      'id: seq:4\ndata: {"type":"TEXT_MESSAGE_END","messageId":"m1"}',
      "",
      'id: seq:5\ndata: {"type":"RUN_FINISHED","threadId":"t1","runId":"r-live","outcome":{"type":"success"}}',
      "",
    ].join("\n");
    vi.stubGlobal("fetch", async (_url: string, init: RequestInit) => {
      bodies.push(JSON.parse(init.body as string));
      return new Response(stream, {
        headers: { "content-type": "text/event-stream" },
      });
    });
    const agent = new RaxorHttpAgent({
      url: "http://127.0.0.1:8787/ag-ui",
      getAccessToken: () => "rx_test",
      threadId: "conv-9",
      conversationId: "conv-9",
      profileId: "default",
    });
    // Simulate reload: a previous page persisted the in-flight run.
    agent.prepareReattach({ runId: "r-live", cursor: "seq:0", conversationId: "conv-9" });
    expect(agent.activeRun()?.runId).toBe("r-live");
    await agent.connectAgent({ runId: "fresh-runtime-id" } as any);
    expect(bodies[0].runId).toBe("r-live");
    expect(bodies[0].forwardedProps.eventCursor).toBe("seq:0");
    expect(bodies[0].forwardedProps.conversationId).toBe("conv-9");
    // Settled run clears the persisted record.
    await new Promise((r) => setTimeout(r, 50));
    expect(agent.activeRun()).toBeUndefined();
  });

  it("connectAgent without an active run rejects instead of duplicating", async () => {
    vi.stubGlobal("localStorage", {
      getItem: () => null,
      setItem: () => undefined,
      removeItem: () => undefined,
    });
    const agent = new RaxorHttpAgent({
      url: "http://127.0.0.1:8787/ag-ui",
      getAccessToken: () => "rx_test",
      conversationId: "conv-none",
    });
    await expect(agent.connectAgent({} as any)).rejects.toThrow(/no active run/);
  });
});

describe("RaxorHttpAgent branch fork (C1)", () => {
  it("declares the fork on exactly one run", async () => {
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
      threadId: "conv-2",
      conversationId: "conv-2",
    });
    agent.prepareBranchFork({
      editedFromMessageId: "m1", branchId: "branch-1",
      parentMessageId: null,
    });
    await agent.runAgent();
    expect(bodies[0].forwardedProps.branchFork).toEqual({
      editedFromMessageId: "m1", branchId: "branch-1",
      parentMessageId: null,
    });
    await agent.runAgent();
    expect(bodies[1].forwardedProps.branchFork).toBeUndefined();
  });
});

describe("ReplaySseBuffer (reattach batched apply)", () => {
  it("buffers until marker, strips it, passes live tail through", () => {
    const b = new ReplaySseBuffer();
    expect(b.push('data: {"type":"RUN_STARTED"}\n\n')).toBeNull();
    expect(b.push('data: {"type":"TEXT_MESSAGE_CONTENT","delta":"hi"}\n\n'))
      .toBeNull();
    const out = b.push(
      'id: seq:9\nevent: CUSTOM\n'
      + 'data: {"type":"CUSTOM","name":"raxor.replay_caught_up"}\n\n'
      + 'data: {"type":"TEXT_MESSAGE_CONTENT","delta":"live"}\n\n');
    expect(out).toContain("RUN_STARTED");
    expect(out).toContain('"delta":"hi"');
    expect(out).toContain('"delta":"live"');
    expect(out).not.toContain("replay_caught_up");
    expect(b.push('data: {"type":"RUN_FINISHED"}\n\n'))
      .toContain("RUN_FINISHED");
  });

  it("marker split across chunks still releases; flush is the fallback", () => {
    const b = new ReplaySseBuffer();
    expect(b.push('data: {"type":"RUN_STARTED"}\n\ndata: {"name":"raxor.replay_'))
      .toBeNull();
    const out = b.push('caught_up"}\n\n');
    expect(out).toContain("RUN_STARTED");
    expect(out).not.toContain("caught_up");
    const c = new ReplaySseBuffer();
    expect(c.push('data: {"type":"RUN_STARTED"}\n\n')).toBeNull();
    expect(c.flush()).toContain("RUN_STARTED");
  });
});

describe("splitSseBlocks (time-sliced replay release)", () => {
  it("splits event blocks, keeps partial tail", () => {
    expect(splitSseBlocks("data: a\n\ndata: b\n\n")).toEqual([
      "data: a\n\n", "data: b\n\n",
    ]);
    expect(splitSseBlocks("id: seq:1\ndata: a\n\ndata: partial"))
      .toEqual(["id: seq:1\ndata: a\n\n", "data: partial"]);
    expect(splitSseBlocks("")).toEqual([]);
  });
});
