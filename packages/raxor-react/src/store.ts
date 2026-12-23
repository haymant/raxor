// Event-reducer store over AG-UI events (CopilotKit pattern: one reactive
// agent state driving chat + panels; implementation is RAXOR's own).
export interface RaxorMessage {
  id: string;
  role: string;
  content: string;
  reasoning?: string;
}
export interface ToolCallState {
  id: string;
  name: string;
  argsText: string;
  args?: unknown;
  status: "running" | "complete" | "error";
  result?: string;
  parentMessageId?: string;
}
export interface InterruptState {
  id: string;
  approvalId?: string;
  capability?: string;
  toolCall?: unknown;
  options?: unknown;
  reason?: string;
}
export type RunStatus = "idle" | "running" | "waiting_approval" | "error";
export interface RaxorState {
  messages: RaxorMessage[];
  toolCalls: Record<string, ToolCallState>;
  sharedState: Record<string, unknown>;
  activities: Record<string, unknown>;
  interrupts: InterruptState[];
  runStatus: RunStatus;
  suggestions: string[];
  error?: string;
  lastRunId?: string;
}

export const initialState: RaxorState = {
  messages: [],
  toolCalls: {},
  sharedState: {},
  activities: {},
  interrupts: [],
  runStatus: "idle",
  suggestions: [],
};

type Ev = Record<string, any>;

function upsertMessage(state: RaxorState, id: string, role: string): RaxorMessage[] {
  if (state.messages.some((m) => m.id === id)) return state.messages;
  return [...state.messages, { id, role, content: "" }];
}
function patchMessage(state: RaxorState, id: string, fn: (m: RaxorMessage) => RaxorMessage): RaxorMessage[] {
  return state.messages.map((m) => (m.id === id ? fn(m) : m));
}

/** Minimal RFC 6902 JSON Patch (add/replace/remove) for STATE_DELTA. */
export function applyJsonPatch(doc: any, ops: any[]): any {
  let root = structuredClone(doc ?? {});
  for (const op of ops ?? []) {
    const parts = String(op.path ?? "").split("/").slice(1)
      .map((p: string) => p.replace(/~1/g, "/").replace(/~0/g, "~"));
    if (parts.length === 0) {
      if (op.op === "add" || op.op === "replace") root = op.value;
      continue;
    }
    let target = root;
    for (const part of parts.slice(0, -1)) {
      if (target[part] == null) target[part] = {};
      target = target[part];
    }
    const key = parts[parts.length - 1];
    if (op.op === "remove") {
      if (Array.isArray(target)) target.splice(Number(key), 1);
      else delete target[key];
    } else if (Array.isArray(target) && key === "-") {
      target.push(op.value);
    } else {
      target[key] = op.value;
    }
  }
  return root;
}

export function reduce(state: RaxorState, event: Ev): RaxorState {
  switch (event.type) {
    case "RUN_STARTED":
      return { ...state, runStatus: "running", error: undefined, lastRunId: event.runId };
    case "RUN_FINISHED": {
      const outcome = event.outcome ?? {};
      if (outcome.type === "interrupt") {
        const interrupts: InterruptState[] = (outcome.interrupts ?? []).map((i: any) => ({
          id: i.id, approvalId: i.id, reason: i.reason,
          ...(state.interrupts.find((x) => x.id === i.id) ?? {}),
        }));
        return { ...state, runStatus: "waiting_approval", interrupts };
      }
      return { ...state, runStatus: "idle", interrupts: [] };
    }
    case "RUN_ERROR":
      return { ...state, runStatus: "error", error: event.message ?? "run error" };
    case "TEXT_MESSAGE_START":
      return { ...state, messages: upsertMessage(state, event.messageId, event.role ?? "assistant") };
    case "TEXT_MESSAGE_CONTENT":
    case "TEXT_MESSAGE_CHUNK": {
      const id = event.messageId ?? "assistant";
      const withMsg = { ...state, messages: upsertMessage(state, id, "assistant") };
      return { ...withMsg, messages: patchMessage(withMsg, id, (m) => ({ ...m, content: m.content + (event.delta ?? "") })) };
    }
    case "REASONING_MESSAGE_CONTENT": {
      const id = event.messageId ?? "assistant";
      const withMsg = { ...state, messages: upsertMessage(state, id, "assistant") };
      return { ...withMsg, messages: patchMessage(withMsg, id, (m) => ({ ...m, reasoning: (m.reasoning ?? "") + (event.delta ?? "") })) };
    }
    case "TOOL_CALL_START":
      return { ...state, toolCalls: { ...state.toolCalls, [event.toolCallId]: {
        id: event.toolCallId, name: event.toolCallName ?? "tool", argsText: "",
        status: "running", parentMessageId: event.parentMessageId } } };
    case "TOOL_CALL_ARGS": {
      const tc = state.toolCalls[event.toolCallId];
      if (!tc) return state;
      const argsText = tc.argsText + (event.delta ?? "");
      let args: unknown;
      try { args = JSON.parse(argsText); } catch { args = undefined; }
      return { ...state, toolCalls: { ...state.toolCalls,
        [event.toolCallId]: { ...tc, argsText, args } } };
    }
    case "TOOL_CALL_RESULT": {
      const tc = state.toolCalls[event.toolCallId];
      if (!tc) return state;
      return { ...state, toolCalls: { ...state.toolCalls,
        [event.toolCallId]: { ...tc, status: "complete", result: String(event.content ?? "") } } };
    }
    case "STATE_SNAPSHOT":
      return { ...state, sharedState: event.snapshot ?? {} };
    case "STATE_DELTA":
      return { ...state, sharedState: applyJsonPatch(state.sharedState, event.delta ?? []) };
    case "MESSAGES_SNAPSHOT":
      return { ...state, messages: (event.messages ?? []).map((m: any) => ({
        id: m.id, role: m.role, content: typeof m.content === "string" ? m.content : "" })) };
    case "ACTIVITY_SNAPSHOT":
      return { ...state, activities: { ...state.activities, [event.messageId ?? event.activityType]: event.content } };
    case "CUSTOM": {
      if (event.name === "raxor.approval.requested") {
        const v = event.value ?? {};
        return { ...state, interrupts: [...state.interrupts.filter((i) => i.id !== v.approvalId), {
          id: v.approvalId, approvalId: v.approvalId, capability: v.capability,
          toolCall: v.toolCall, options: v.options }] };
      }
      if (event.name === "raxor.suggestions") {
        return { ...state, suggestions: event.value ?? [] };
      }
      return state;
    }
    default:
      return state;
  }
}

export class RaxorStore {
  private state: RaxorState = initialState;
  private listeners = new Set<() => void>();
  private scheduled = false;
  getState = (): RaxorState => this.state;
  subscribe = (fn: () => void): (() => void) => {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  };
  dispatch = (event: Ev): void => {
    this.state = reduce(this.state, event);
    if (!this.scheduled) {
      this.scheduled = true;
      queueMicrotask(() => {
        this.scheduled = false;
        this.listeners.forEach((fn) => fn());
      });
    }
  };
  addUserMessage = (id: string, content: string): void => {
    this.state = { ...this.state, messages: [...this.state.messages, { id, role: "user", content }] };
    this.listeners.forEach((fn) => fn());
  };
  setSuggestions = (suggestions: string[]): void => {
    this.state = { ...this.state, suggestions };
    this.listeners.forEach((fn) => fn());
  };
  clearInterrupts = (): void => {
    this.state = { ...this.state, interrupts: [] };
    this.listeners.forEach((fn) => fn());
  };
}
