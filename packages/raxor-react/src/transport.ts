import { HttpAgent } from "@ag-ui/client";

export interface RaxorHttpAgentConfig {
  url: string;
  getAccessToken: () => string | Promise<string>;
  agentId?: string;
  threadId?: string;
  conversationId?: string;
  profileId?: string;
  workspaceId?: string;
  /** REST base for cancel/approval calls; defaults to url origin + /api/v1. */
  restBaseUrl?: string;
}

/**
 * AG-UI HttpAgent with RAXOR auth/correlation. Bearer token is fetched per
 * request (never bundled); SSE `id:` lines are captured as the replay cursor.
 */
export class RaxorHttpAgent extends HttpAgent {
  lastEventCursor: string | undefined;
  private cfg: RaxorHttpAgentConfig;

  constructor(cfg: RaxorHttpAgentConfig) {
    super({
      url: cfg.url,
      agentId: cfg.agentId ?? "raxor",
      threadId: cfg.threadId,
      fetch: async (url, init) => {
        const token = await cfg.getAccessToken();
        const headers = new Headers(init.headers);
        headers.set("authorization", `Bearer ${token}`);
        headers.set("accept", "text/event-stream");
        const res = await fetch(url, { ...init, headers });
        if (res.body) {
          const [a, b] = res.body.tee();
          void this.captureCursor(b);
          return new Response(a, res);
        }
        return res;
      },
    });
    this.cfg = cfg;
  }

  private async captureCursor(body: ReadableStream<Uint8Array>): Promise<void> {
    const reader = body.getReader();
    const decoder = new TextDecoder();
    let buf = "";
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      buf += decoder.decode(value, { stream: true });
      const lines = buf.split("\n");
      buf = lines.pop() ?? "";
      for (const line of lines) {
        if (line.startsWith("id:")) this.lastEventCursor = line.slice(3).trim();
      }
    }
  }

  restBase(): string {
    if (this.cfg.restBaseUrl) return this.cfg.restBaseUrl.replace(/\/$/, "");
    return new URL(this.cfg.url).origin + "/api/v1";
  }

  async rest(path: string, init: RequestInit = {}): Promise<Response> {
    const token = await this.cfg.getAccessToken();
    const headers = new Headers(init.headers);
    headers.set("authorization", `Bearer ${token}`);
    if (init.body && !(init.body instanceof FormData)) headers.set("content-type", "application/json");
    return fetch(this.restBase() + path, { ...init, headers });
  }

  /** Abort local stream AND durably cancel server-side (CopilotKit stop
   *  convention + RAXOR durable cancellation). */
  async cancel(runId: string): Promise<void> {
    this.abortRun();
    await this.rest(`/runs/${runId}/cancel`, { method: "POST", body: "{}" }).catch(() => undefined);
  }

  /**
   * A6 cross-conversation approvals queue: resume a durable gate
   * (approval/elicitation) for a conversation whose runtime is not
   * mounted here. REST decision/answer must land first; this drains
   * the continuation stream so the run completes and persists
   * server-side, ready to hydrate when that conversation opens.
   */
  async resumeGate(
    conversationId: string,
    resume: { interruptId: string; status: "resolved" | "cancelled";
              payload?: unknown }[],
  ): Promise<void> {
    const token = await this.cfg.getAccessToken();
    const res = await fetch(this.cfg.url, {
      method: "POST",
      headers: {
        authorization: `Bearer ${token}`,
        "content-type": "application/json",
        accept: "text/event-stream",
      },
      body: JSON.stringify({
        threadId: conversationId,
        runId: crypto.randomUUID(),
        messages: [],
        tools: [],
        context: [],
        state: {},
        forwardedProps: this.forwardedProps({
          conversationId,
          eventCursor: undefined,
        }),
        resume,
      }),
    });
    if (!res.ok) throw new Error(`resume failed (${res.status})`);
    if (res.body) {
      const reader = res.body.getReader();
      for (;;) {
        const { done } = await reader.read();
        if (done) break;
      }
    }
  }

  forwardedProps(extra: Record<string, unknown> = {}): Record<string, unknown> {
    return {
      conversationId: this.cfg.conversationId,
      profileId: this.cfg.profileId,
      workspaceId: this.cfg.workspaceId,
      eventCursor: this.lastEventCursor,
      ...extra,
    };
  }

  /** Switch the ACP profile (agent) used by subsequent runs. */
  setProfileId(profileId: string | undefined): void {
    this.cfg = { ...this.cfg, profileId };
  }

  get profileId(): string | undefined {
    return this.cfg.profileId;
  }

  /** Bind the workspace whose root becomes the ACP session cwd. */
  setWorkspaceId(workspaceId: string | undefined): void {
    this.cfg = { ...this.cfg, workspaceId };
  }

  get workspaceId(): string | undefined {
    return this.cfg.workspaceId;
  }

  /**
   * Inject RAXOR forwardedProps defaults on every run, whichever runtime
   * drives the agent (our provider, assistant-ui react-ag-ui, ...).
   * Caller-supplied forwardedProps win per key.
   */
  override runAgent(
    parameters: Parameters<HttpAgent["runAgent"]>[0] = {},
    subscriber?: Parameters<HttpAgent["runAgent"]>[1],
    ...rest: unknown[]
  ): ReturnType<HttpAgent["runAgent"]> {
    const merged = {
      ...parameters,
      forwardedProps: this.forwardedProps(
        (parameters?.forwardedProps ?? {}) as Record<string, unknown>,
      ),
    };
    return (super.runAgent as (...args: unknown[]) => ReturnType<HttpAgent["runAgent"]>)(
      merged, subscriber, ...rest,
    );
  }
}
