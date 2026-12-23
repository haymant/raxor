import React, {
  createContext, useCallback, useContext, useEffect, useMemo, useRef,
  useState, useSyncExternalStore, type ReactNode,
} from "react";
import { RaxorHttpAgent, type RaxorHttpAgentConfig } from "./transport";
import { RaxorStore, type InterruptState, type RaxorState, type ToolCallState } from "./store";

export interface FrontendTool {
  name: string;
  description: string;
  parameters: Record<string, unknown>; // JSON Schema
  handler: (args: any) => Promise<unknown> | unknown;
  render?: (props: { args: any; status: string; result?: string }) => ReactNode;
}
export type ToolRenderer = (props: { toolCall: ToolCallState }) => ReactNode;
export type ComponentRenderer = (props: { props: any }) => ReactNode;

interface Registry {
  frontendTools: Map<string, FrontendTool>;
  renderTools: Map<string, ToolRenderer>;
  defaultRenderTool?: ToolRenderer;
  components: Map<string, ComponentRenderer>;
  contextEntries: Map<string, { description: string; value: string }>;
  hitl: Map<string, { name: string; render: (p: { interrupt: InterruptState; respond: (d: string) => void }) => ReactNode }>;
}

export interface RaxorContextValue {
  agent: RaxorHttpAgent;
  store: RaxorStore;
  registry: Registry;
  registryVersion: number;
  bumpRegistry: () => void;
  runAgent: (prompt: string) => Promise<void>;
  stopAgent: () => Promise<void>;
  decideApproval: (approvalId: string, decision: string) => Promise<void>;
  threadId: string;
}

const Ctx = createContext<RaxorContextValue | null>(null);

export function useRaxor(): RaxorContextValue {
  const v = useContext(Ctx);
  if (!v) throw new Error("useRaxor must be used inside <RaxorProvider>");
  return v;
}

/** CopilotKit useAgent equivalent: reactive agent state. */
export function useRaxorAgent(): { state: RaxorState; agent: RaxorHttpAgent } {
  const { agent, store } = useRaxor();
  const state = useSyncExternalStore(store.subscribe, store.getState, store.getState);
  return { state, agent };
}

export interface RaxorProviderProps extends RaxorHttpAgentConfig {
  children: ReactNode;
}

export function RaxorProvider(props: RaxorProviderProps) {
  const { children, ...cfg } = props;
  const threadId = cfg.threadId ?? cfg.conversationId ?? "default";
  const agentRef = useRef<RaxorHttpAgent | undefined>(undefined);
  if (!agentRef.current) agentRef.current = new RaxorHttpAgent({ ...cfg, threadId });
  const agent = agentRef.current;
  const storeRef = useRef<RaxorStore | undefined>(undefined);
  if (!storeRef.current) storeRef.current = new RaxorStore();
  const store = storeRef.current;
  const registryRef = useRef<Registry | undefined>(undefined);
  if (!registryRef.current) {
    registryRef.current = {
      frontendTools: new Map(), renderTools: new Map(), components: new Map(),
      contextEntries: new Map(), hitl: new Map(),
    };
  }
  const registry = registryRef.current;
  const [registryVersion, setRegistryVersion] = useState(0);
  const bumpRegistry = useCallback(() => setRegistryVersion((v) => v + 1), []);
  const currentRun = useRef<string>("");

  useEffect(() => {
    const sub = agent.subscribe({
      onEvent: ({ event }: any) => store.dispatch(event),
    } as any);
    return () => sub.unsubscribe();
  }, [agent, store]);

  const runOnce = useCallback(async (extra: Record<string, unknown> = {}) => {
    const tools = [...registry.frontendTools.values()].map((t) => ({
      name: t.name, description: t.description, parameters: t.parameters,
    }));
    const context = [...registry.contextEntries.values()];
    const result: any = await agent.runAgent({
      tools, context,
      forwardedProps: agent.forwardedProps(extra),
      ...(extra.resume ? { resume: extra.resume as any } : {}),
    } as any);
    return result;
  }, [agent, registry]);

  const runAgent = useCallback(async (prompt: string) => {
    const id = crypto.randomUUID();
    currentRun.current = id;
    store.addUserMessage(id, prompt);
    agent.addMessage({ id, role: "user", content: prompt } as any);
    // Frontend-tool loop: pending tool calls execute locally, results go
    // back as tool messages in a follow-up run (AG-UI convention).
    for (let i = 0; i < 5; i++) {
      const result = await runOnce();
      const pending: string[] = result?.pendingToolCallIds ?? [];
      if (!pending.length) break;
      let executed = false;
      for (const toolCallId of pending) {
        const tc = store.getState().toolCalls[toolCallId];
        const tool = tc && registry.frontendTools.get(tc.name);
        if (!tool) continue;
        const out = await tool.handler(tc.args ?? {});
        agent.addMessage({
          id: crypto.randomUUID(), role: "tool", toolCallId,
          content: typeof out === "string" ? out : JSON.stringify(out),
        } as any);
        executed = true;
      }
      if (!executed) break;
    }
  }, [agent, registry, runOnce, store]);

  const stopAgent = useCallback(async () => {
    const runId = store.getState().lastRunId;
    if (runId) await agent.cancel(runId);
    else agent.abortRun();
  }, [agent, store]);

  /** REST decision is authoritative; AG-UI resume only continues the run. */
  const decideApproval = useCallback(async (approvalId: string, decision: string) => {
    const res = await agent.rest(`/approvals/${approvalId}/decision`, {
      method: "POST", body: JSON.stringify({ decision }),
    });
    if (!res.ok) throw new Error(`approval decision failed: ${res.status}`);
    store.clearInterrupts();
    await runOnce({
      resume: [{
        interruptId: approvalId, status: "resolved",
        payload: { approvalId, decision },
      }],
    });
  }, [agent, runOnce, store]);

  const value = useMemo<RaxorContextValue>(() => ({
    agent, store, registry, registryVersion, bumpRegistry,
    runAgent, stopAgent, decideApproval, threadId,
  }), [agent, store, registry, registryVersion, bumpRegistry, runAgent, stopAgent, decideApproval, threadId]);

  return <Ctx.Provider value={value}>{children}</Ctx.Provider>;
}

// ---- Registration hooks (CopilotKit patterns, RAXOR names) ----

export function useRaxorFrontendTool(tool: FrontendTool): void {
  const { registry, bumpRegistry } = useRaxor();
  useEffect(() => {
    registry.frontendTools.set(tool.name, tool);
    bumpRegistry();
    return () => { registry.frontendTools.delete(tool.name); bumpRegistry(); };
  }, [registry, bumpRegistry, tool.name]); // eslint-disable-line react-hooks/exhaustive-deps
}

export function useRaxorRenderTool(name: string, render: ToolRenderer): void {
  const { registry, bumpRegistry } = useRaxor();
  useEffect(() => {
    registry.renderTools.set(name, render);
    bumpRegistry();
    return () => { registry.renderTools.delete(name); bumpRegistry(); };
  }, [registry, bumpRegistry, name]); // eslint-disable-line react-hooks/exhaustive-deps
}

export function useRaxorDefaultRenderTool(render: ToolRenderer): void {
  const { registry, bumpRegistry } = useRaxor();
  useEffect(() => {
    registry.defaultRenderTool = render;
    bumpRegistry();
    return () => { registry.defaultRenderTool = undefined; bumpRegistry(); };
  }, [registry, bumpRegistry]); // eslint-disable-line react-hooks/exhaustive-deps
}

/** Static generative UI: registered component the agent can render by name. */
export function useRaxorComponent(name: string, render: ComponentRenderer): void {
  const { registry, bumpRegistry } = useRaxor();
  useEffect(() => {
    registry.components.set(name, render);
    bumpRegistry();
    return () => { registry.components.delete(name); bumpRegistry(); };
  }, [registry, bumpRegistry, name]); // eslint-disable-line react-hooks/exhaustive-deps
}

export function useRaxorContext(description: string, value: string): void {
  const { registry } = useRaxor();
  useEffect(() => {
    registry.contextEntries.set(description, { description, value });
    return () => { registry.contextEntries.delete(description); };
  }, [registry, description, value]);
}

export function useRaxorSuggestions(suggestions: string[]): void {
  const { store } = useRaxor();
  useEffect(() => { store.setSuggestions(suggestions); }, [store, suggestions.join("\n")]); // eslint-disable-line react-hooks/exhaustive-deps
}

/** Human-in-the-loop card for an approval capability (default: all). */
export function useRaxorHumanInTheLoop(
  name: string,
  render: (p: { interrupt: InterruptState; respond: (d: string) => void }) => ReactNode,
): void {
  const { registry, bumpRegistry } = useRaxor();
  useEffect(() => {
    registry.hitl.set(name, { name, render });
    bumpRegistry();
    return () => { registry.hitl.delete(name); bumpRegistry(); };
  }, [registry, bumpRegistry, name]); // eslint-disable-line react-hooks/exhaustive-deps
}

export function useRaxorInterrupt(): InterruptState[] {
  return useRaxorAgent().state.interrupts;
}

export interface RaxorThread {
  id: string;
  title?: string;
  archivedAt?: string | null;
  updatedAt?: string;
  [k: string]: unknown;
}

/** Threads are RAXOR REST conversations (no commercial Intelligence dep). */
export function useRaxorThreads(): {
  threads: RaxorThread[];
  refresh: () => Promise<void>;
  createThread: (title?: string) => Promise<RaxorThread>;
  archiveThread: (id: string) => Promise<void>;
} {
  const { agent } = useRaxor();
  const [threads, setThreads] = useState<RaxorThread[]>([]);
  const refresh = useCallback(async () => {
    const res = await agent.rest("/conversations?limit=100");
    if (res.ok) {
      const data = await res.json();
      setThreads(Array.isArray(data) ? data : (data.items ?? []));
    }
  }, [agent]);
  useEffect(() => { void refresh(); }, [refresh]);
  const createThread = useCallback(async (title?: string) => {
    const res = await agent.rest("/conversations", {
      method: "POST", body: JSON.stringify({ title: title ?? "New conversation" }),
    });
    const created = await res.json();
    await refresh();
    return created;
  }, [agent, refresh]);
  const archiveThread = useCallback(async (id: string) => {
    await agent.rest(`/conversations/${id}/archive`, { method: "POST", body: "{}" });
    await refresh();
  }, [agent, refresh]);
  return { threads, refresh, createThread, archiveThread };
}
