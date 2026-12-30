import { HttpAgent } from "@ag-ui/client";

export interface RaxorHttpAgentConfig {
  url: string;
  getAccessToken: () => string | Promise<string>;
  agentId?: string;
  threadId?: string;
  conversationId?: string;
  profileId?: string;
  workspaceId?: string;
  /** Template params for `executor_kind=workflow` profiles, sent as
   *  `forwardedProps.workflowParams` on every run (the bridge maps
   *  the prompt text to a declared string `prompt` param itself). */
  workflowParams?: Record<string, unknown>;
  /** C2 host frontend tool declarations (name/description/
   *  parameters), sent as AG-UI `tools` on every run; the server
   *  exposes them to the agent as MCP tools. */
  frontendTools?: { name: string; description: string;
                    parameters?: Record<string, unknown> }[];
  /** REST base for cancel/approval calls; defaults to url origin + /api/v1. */
  restBaseUrl?: string;
}

/** C1 edit fork: declared to the server on the next run only. */
export interface RaxorBranchFork {
  editedFromMessageId: string;
  branchId: string;
  parentMessageId?: string | null;
}

export interface RaxorActiveRun {
  runId: string;
  cursor?: string;
  conversationId?: string;
}

/**
 * AG-UI HttpAgent with RAXOR auth/correlation. Bearer token is fetched per
 * request (never bundled); SSE `id:` lines are captured as the replay cursor.
 *
 * A1 resumable-stream reattach: the in-flight runId + event cursor are
 * persisted per conversation (localStorage) as events stream in, so a
 * reload/disconnect mid-run can reattach via connect()/connectAgent()
 * (assistant-ui history `unstable_resume`) — the server replays events
 * after the cursor and live-tails until the run settles. A settled
 * run (success/cancelled/error) clears the record; an interrupt
 * (approval/elicitation park) keeps it so reload restores the gate.
 */
/**
 * Reattach replay buffer (LI 2026-12-30): replaying a long run
 * event-by-event re-rendered the thread per event and froze the
 * page (~20s, Chrome kill prompt) even though history painted
 * immediately. Buffer SSE text until the server's synthetic
 * raxor.replay_caught_up marker, strip the marker, then release
 * the whole replay as one chunk so the runtime applies it in a
 * single batch. Live tail after the marker passes through.
 * Fallback: flush() on stream end / timeout (older server with
 * no marker) releases whatever buffered — never hangs.
 */
export class ReplaySseBuffer {
  private buf = "";
  done = false;

  /** Returns text to emit now, or null while still buffering. */
  push(chunk: string): string | null {
    if (this.done) return chunk;
    this.buf += chunk;
    const markerAt = this.buf.indexOf("raxor.replay_caught_up");
    if (markerAt < 0) return null;
    // Strip the marker's whole SSE block (id/event/data lines).
    const blockStart = this.buf.lastIndexOf("\n\n", markerAt);
    const blockEnd = this.buf.indexOf("\n\n", markerAt);
    const before = blockStart >= 0
      ? this.buf.slice(0, blockStart + 2) : "";
    const after = blockEnd >= 0 ? this.buf.slice(blockEnd + 2) : "";
    this.buf = "";
    this.done = true;
    return before + after;
  }

  flush(): string {
    const out = this.buf;
    this.buf = "";
    this.done = true;
    return out;
  }
}

/** Split SSE text into event blocks (each ending \n\n). */
export function splitSseBlocks(text: string): string[] {
  if (!text) return [];
  const parts = text.split("\n\n");
  const tail = parts.pop() ?? "";
  const blocks = parts.filter(Boolean).map((b) => `${b}\n\n`);
  if (tail) blocks.push(tail);
  return blocks;
}

export class RaxorHttpAgent extends HttpAgent {
  lastEventCursor: string | undefined;
  private cfg: RaxorHttpAgentConfig;
  private pendingReattach: RaxorActiveRun | undefined;
  private pendingBranchFork: RaxorBranchFork | undefined;
  private replayBufferArmed = false;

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
          void this.captureStream(b);
          if (this.replayBufferArmed) {
            this.replayBufferArmed = false;
            return new Response(this.bufferReplay(a), res);
          }
          return new Response(a, res);
        }
        return res;
      },
    });
    this.cfg = cfg;
  }

  private storageKey(): string | undefined {
    const conv = this.cfg.conversationId ?? this.cfg.threadId;
    return conv ? `raxor-active-run:${conv}` : undefined;
  }

  /** Persisted in-flight run for this conversation, if any. */
  activeRun(): RaxorActiveRun | undefined {
    const key = this.storageKey();
    if (!key) return undefined;
    try {
      const raw = globalThis.localStorage?.getItem(key);
      if (!raw) return undefined;
      const parsed = JSON.parse(raw);
      return parsed?.runId ? parsed : undefined;
    } catch {
      return undefined;
    }
  }

  private storeActiveRun(run: RaxorActiveRun | undefined): void {
    const key = this.storageKey();
    if (!key) return;
    try {
      if (run) globalThis.localStorage?.setItem(key, JSON.stringify(run));
      else globalThis.localStorage?.removeItem(key);
    } catch { /* private mode: reattach is best-effort */ }
  }

  clearActiveRun(): void {
    this.storeActiveRun(undefined);
    this.pendingReattach = undefined;
  }

  /** Arm the next run as a C1 edit fork (consumed once). The UI
   *  appends the edited message as a sibling of the original; the
   *  server forks branch/session semantics from this declaration. */
  prepareBranchFork(fork: RaxorBranchFork): void {
    this.pendingBranchFork = fork;
  }

  /** Arm the next connect() to reattach this run (history load
   *  verifies server-side status first, then calls this). */
  prepareReattach(run: RaxorActiveRun): void {
    this.pendingReattach = run;
    this.storeActiveRun(run);
  }

  /** Buffer a reattach replay until its caught-up marker, then
   *  release it time-sliced (15 events / frame): one big chunk
   *  still froze the page because the runtime applies events
   *  sequentially with a render each (LI 2026-12-30, fix v1
   *  insufficient). Slicing yields the main thread between
   *  batches so composer/tooltip stay responsive while the
   *  segment counts up. A 3s fallback flush covers servers
   *  that never send the marker. */
  private bufferReplay(
    body: ReadableStream<Uint8Array>,
  ): ReadableStream<Uint8Array> {
    const buffer = new ReplaySseBuffer();
    const decoder = new TextDecoder();
    const encoder = new TextEncoder();
    let timer: ReturnType<typeof setTimeout> | undefined;
    let slicing = false;
    const pendingLive: string[] = [];
    const enqueueSliced = async (
      text: string,
      controller: TransformStreamDefaultController<Uint8Array>,
    ) => {
      const blocks = splitSseBlocks(text);
      for (let i = 0; i < blocks.length; i += 15) {
        controller.enqueue(
          encoder.encode(blocks.slice(i, i + 15).join("")));
        if (i + 15 < blocks.length)
          await new Promise((r) => setTimeout(r, 16));
      }
    };
    return body.pipeThrough(new TransformStream<Uint8Array, Uint8Array>({
      async transform(chunk, controller) {
        const out = buffer.push(decoder.decode(chunk, { stream: true }));
        if (slicing) {
          if (out) pendingLive.push(out);
          return;
        }
        if (out) {
          if (timer) clearTimeout(timer);
          slicing = true;
          await enqueueSliced(out, controller);
          slicing = false;
          for (const live of pendingLive.splice(0))
            controller.enqueue(encoder.encode(live));
        } else if (!timer) {
          timer = setTimeout(() => {
            const rest = buffer.flush();
            if (!rest) return;
            slicing = true;
            void enqueueSliced(rest, controller).then(() => {
              slicing = false;
              for (const live of pendingLive.splice(0))
                controller.enqueue(encoder.encode(live));
            });
          }, 3000);
        }
      },
      flush(controller) {
        if (timer) clearTimeout(timer);
        const rest = buffer.flush()
          + decoder.decode();
        if (rest) controller.enqueue(encoder.encode(rest));
      },
    }));
  }

  private async captureStream(body: ReadableStream<Uint8Array>): Promise<void> {
    const reader = body.getReader();
    const decoder = new TextDecoder();
    let buf = "";
    let runId: string | undefined;
    // Cursor persistence is throttled: replaying a long run emits
    // thousands of SSE ids, and a synchronous localStorage write
    // per event froze the page on reload (LI 2026-12-28). The
    // cursor only needs to be recent, not exact — reattach
    // replays from seq:0 for the partial message anyway.
    let lastStoreAt = 0;
    const storeCursor = (force = false) => {
      if (!runId) return;
      const now = Date.now();
      if (!force && now - lastStoreAt < 1000) return;
      lastStoreAt = now;
      this.storeActiveRun({
        runId,
        cursor: this.lastEventCursor,
        conversationId: this.cfg.conversationId,
      });
    };
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      buf += decoder.decode(value, { stream: true });
      const lines = buf.split("\n");
      buf = lines.pop() ?? "";
      for (const line of lines) {
        if (line.startsWith("id:")) {
          this.lastEventCursor = line.slice(3).trim();
          storeCursor();
        } else if (line.startsWith("data:")
            // Only run-lifecycle events matter here; parsing every
            // text/tool delta duplicated the aggregator's work.
            && (line.includes('"RUN_STARTED"')
              || line.includes('"RUN_FINISHED"')
              || line.includes('"RUN_ERROR"'))) {
          try {
            const ev = JSON.parse(line.slice(5).trim());
            if (ev.type === "RUN_STARTED" && ev.runId) {
              runId = ev.runId;
              this.storeActiveRun({
                runId: ev.runId,
                cursor: this.lastEventCursor,
                conversationId: this.cfg.conversationId,
              });
            } else if (ev.type === "RUN_FINISHED") {
              if (ev.outcome?.type === "interrupt") {
                // Parked on a gate: keep the record so reload can
                // replay to the interrupt and restore the card.
                if (ev.runId) runId = ev.runId;
                if (runId) {
                  this.storeActiveRun({
                    runId,
                    cursor: this.lastEventCursor,
                    conversationId: this.cfg.conversationId,
                  });
                }
              } else {
                this.storeActiveRun(undefined);
                runId = undefined;
              }
            } else if (ev.type === "RUN_ERROR") {
              this.storeActiveRun(undefined);
              runId = undefined;
            }
          } catch { /* keepalive / partial line */ }
        }
      }
    }
    storeCursor(true);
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
        tools: this.cfg.frontendTools ?? [],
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
      ...(this.cfg.workflowParams
          && Object.keys(this.cfg.workflowParams).length
        ? { workflowParams: this.cfg.workflowParams } : {}),
      eventCursor: this.lastEventCursor,
      ...extra,
    };
  }

  /** Consume a pending C1 fork for the run being started. Only
   *  runAgent (a real new run) consumes it — reattach/resume paths
   *  must not steal the declaration. */
  private takeBranchFork(): RaxorBranchFork | undefined {
    const fork = this.pendingBranchFork;
    this.pendingBranchFork = undefined;
    return fork;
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

  /** C2: update host frontend tool declarations for later runs. */
  setFrontendTools(
    tools: RaxorHttpAgentConfig["frontendTools"],
  ): void {
    this.cfg = { ...this.cfg, frontendTools: tools };
  }

  get workspaceId(): string | undefined {
    return this.cfg.workspaceId;
  }

  /** Template params for workflow profiles (composer params form);
   *  undefined/empty clears them so template defaults apply. */
  setWorkflowParams(params: Record<string, unknown> | undefined): void {
    this.cfg = { ...this.cfg, workflowParams: params };
  }

  get workflowParams(): Record<string, unknown> | undefined {
    return this.cfg.workflowParams;
  }

  /**
   * A1 reattach: assistant-ui calls connectAgent() when history load
   * returns `unstable_resume`. Rewrite the fresh runId the runtime
   * generated to the persisted in-flight run + cursor so the server
   * replays/live-tails that run instead of starting a duplicate.
   */
  override connectAgent(
    parameters: Parameters<HttpAgent["connectAgent"]>[0] = {},
    subscriber?: Parameters<HttpAgent["connectAgent"]>[1],
  ): ReturnType<HttpAgent["connectAgent"]> {
    const reattach = this.pendingReattach ?? this.activeRun();
    if (!reattach) {
      return Promise.reject(
        new Error("raxor: no active run to reattach"));
    }
    this.pendingReattach = undefined;
    this.replayBufferArmed = true;
    return this.runAgent(
      {
        ...(parameters as Record<string, unknown>),
        runId: reattach.runId,
        forwardedProps: {
          ...((parameters as any)?.forwardedProps ?? {}),
          eventCursor: reattach.cursor ?? "seq:0",
        },
      } as Parameters<HttpAgent["runAgent"]>[0],
      subscriber as Parameters<HttpAgent["runAgent"]>[1],
    ) as ReturnType<HttpAgent["connectAgent"]>;
  }

  /** AG-UI connect() seam (other runtimes): same rewrite as
   *  connectAgent, at the Observable level. */
  protected override connect(input: any): any {
    const reattach = this.pendingReattach ?? this.activeRun();
    if (!reattach) return super.connect(input);
    this.pendingReattach = undefined;
    this.replayBufferArmed = true;
    return super.run({
      ...input,
      runId: reattach.runId,
      forwardedProps: this.forwardedProps({
        ...(input.forwardedProps ?? {}),
        eventCursor: reattach.cursor ?? "seq:0",
      }),
    });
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
    const fork = this.takeBranchFork();
    const declared = this.cfg.frontendTools ?? [];
    const callerTools = ((parameters as any)?.tools ?? []) as any[];
    const merged = {
      ...parameters,
      // C2: host frontend tools ride AG-UI `tools` (deduped by
      // name; caller declarations win). The server registers them
      // for the frontend MCP server the agent calls mid-prompt.
      tools: [
        ...callerTools,
        ...declared.filter(
          (t) => !callerTools.some((c) => c?.name === t.name)),
      ],
      forwardedProps: this.forwardedProps({
        ...((parameters?.forwardedProps ?? {}) as Record<string, unknown>),
        ...(fork ? { branchFork: fork } : {}),
      }),
    };
    return (super.runAgent as (...args: unknown[]) => ReturnType<HttpAgent["runAgent"]>)(
      merged, subscriber, ...rest,
    );
  }
}
