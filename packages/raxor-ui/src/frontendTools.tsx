import React, { useEffect, useRef, useState } from "react";
import { ShieldAlert } from "lucide-react";

/**
 * C2 frontend tools / interactables in @raxor.ai/ui.
 *
 * The host page registers tools via `<RaxorChat frontendTools={…}/>`;
 * they are declared to the server per run (AG-UI `tools`) and the
 * bridge exposes them to the ACP agent as a real MCP server
 * (`raxor-frontend`, passed in session/new mcpServers) — real
 * agents refuse prompt-text tool catalogs (Copilot, LI 2026-12-25).
 * When the agent calls one mid-prompt, the server queues the call
 * for this conversation; this component polls for pending calls,
 * executes the host handler entirely client-side (mutating tools
 * only after an approval-style confirm; declining returns an error
 * result), and posts the result back, unblocking the agent.
 * Results are recorded as tool-call parts on the assistant message.
 * There are no client-originated shared-state writes: a frontend
 * tool cannot mutate AG-UI state — its only channel back is its
 * result. Note: tools are NOT registered with assistant-ui's
 * frontend-tool runtime anymore; that path executed on the
 * tool-call part and would double-execute MCP calls.
 */
export interface RaxorFrontendTool {
  /** Tool name the agent calls (letters/digits/_/-, starts with a letter). */
  name: string;
  description: string;
  /** JSON Schema for the arguments object. Default: empty object. */
  parameters?: Record<string, unknown>;
  /** Mutating tools ask the user to confirm before executing. */
  mutating?: boolean;
  handler: (args: any) => unknown | Promise<unknown>;
  /** "standalone" keeps charts/tables/approval-style results
   *  outside the folded tool group (assistant-ui display opt-in);
   *  a custom render implies standalone. Default inline/folded. */
  display?: "standalone" | "inline";
  /** Optional custom renderer for the tool-call part. */
  render?: (props: { args: any; result?: any; status?: any }) => React.ReactNode;
}

interface PendingConfirm {
  id: number;
  tool: RaxorFrontendTool;
  args: any;
  resolve: (ok: boolean) => void;
}

export type RequestFrontendConfirm = (
  tool: RaxorFrontendTool, args: any,
) => Promise<boolean>;

/** Approval-style confirm queue for mutating frontend tools. */
export function useFrontendToolConfirms(): {
  requestConfirm: RequestFrontendConfirm;
  confirmCard: React.ReactNode;
} {
  const [queue, setQueue] = useState<PendingConfirm[]>([]);
  const nextId = useRef(1);
  const requestConfirm = React.useCallback<RequestFrontendConfirm>(
    (tool, args) => new Promise<boolean>((resolve) => {
      setQueue((q) => [...q, { id: nextId.current++, tool, args, resolve }]);
    }),
    [],
  );
  const current = queue[0];
  const decide = (ok: boolean) => {
    if (!current) return;
    current.resolve(ok);
    setQueue((q) => q.slice(1));
  };
  const confirmCard = current ? (
    <div className="rx-approval rx-frontend-confirm" role="alertdialog"
      aria-label="Frontend tool confirmation"
      data-slot="frontend-tool-confirm">
      <div className="rx-frontend-confirm-head">
        <ShieldAlert size={16} aria-hidden />
        <span>
          Agent wants to run <code>{current.tool.name}</code> in this page
          {current.tool.mutating ? " (mutating)" : ""}
        </span>
      </div>
      <p className="rx-frontend-confirm-desc">{current.tool.description}</p>
      <pre className="rx-code">{JSON.stringify(current.args ?? {}, null, 2)}</pre>
      <div className="rx-frontend-confirm-actions">
        <button type="button" className="btn btn-primary"
          onClick={() => decide(true)}>
          Confirm
        </button>
        <button type="button" className="btn" onClick={() => decide(false)}>
          Decline
        </button>
      </div>
    </div>
  ) : null;
  return { requestConfirm, confirmCard };
}

/** Polls the server for agent MCP frontend-tool calls for this
 *  conversation and executes them in the host handlers. */
export function FrontendTools({ tools, requestConfirm, agent,
  conversationId }: {
  tools?: RaxorFrontendTool[];
  requestConfirm: RequestFrontendConfirm;
  agent?: { rest: (path: string, init?: RequestInit) => Promise<Response> };
  conversationId?: string;
}) {
  const toolsRef = useRef(tools);
  toolsRef.current = tools;
  const seenRef = useRef<Set<string>>(new Set());
  const busyRef = useRef(false);
  useEffect(() => {
    if (!tools?.length || !agent || !conversationId) return;
    let live = true;
    const tick = async () => {
      if (!live || busyRef.current) return;
      busyRef.current = true;
      try {
        const res = await agent.rest(
          `/conversations/${encodeURIComponent(conversationId)}/frontend-tool-calls`);
        if (!res.ok) return;
        const body = await res.json().catch(() => ({}));
        for (const call of body.items ?? []) {
          if (!live || seenRef.current.has(call.id)) continue;
          seenRef.current.add(call.id);
          const tool = (toolsRef.current ?? [])
            .find((t) => t.name === call.name);
          let payload: any;
          if (!tool) {
            payload = { error: `frontend tool ${call.name} not registered in this page` };
          } else if (tool.mutating
              && !(await requestConfirm(tool, call.args ?? {}))) {
            payload = { error: `user declined frontend tool ${tool.name}` };
          } else {
            try {
              payload = { result: await tool.handler(call.args ?? {}) };
            } catch (e: any) {
              payload = { error: String(e?.message ?? e) };
            }
          }
          await agent.rest(
            `/frontend-tool-calls/${encodeURIComponent(call.id)}/result`,
            { method: "POST", body: JSON.stringify(payload) })
            .catch(() => undefined);
        }
      } catch { /* server unreachable; next tick retries */ }
      finally { busyRef.current = false; }
    };
    void tick();
    const timer = setInterval(tick, 500);
    return () => { live = false; clearInterval(timer); };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [!!tools?.length, agent, conversationId, requestConfirm]);
  return null;
}

/** Pure helper (unit-tested): names that would collide/duplicate. */
export function frontendToolNameError(
  tools: RaxorFrontendTool[] | undefined,
): string | null {
  if (!tools) return null;
  const seen = new Set<string>();
  for (const tool of tools) {
    if (!/^[A-Za-z][A-Za-z0-9_-]{0,63}$/.test(tool.name)) {
      return `invalid frontend tool name ${JSON.stringify(tool.name)}`;
    }
    if (seen.has(tool.name)) return `duplicate frontend tool ${tool.name}`;
    seen.add(tool.name);
  }
  return null;
}
