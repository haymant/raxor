import React, { useState, type ReactNode } from "react";
import { useRaxor, useRaxorAgent } from "./provider";
import type { InterruptState, RaxorMessage, ToolCallState } from "./store";

/** Safe minimal markdown: escape HTML, code fences, inline code, bold, links. */
export function renderMarkdown(src: string): string {
  const esc = src.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  return esc
    .replace(/```(\w*)\n([\s\S]*?)```/g, (_m, _l, code) => `<pre class="rx-code"><code>${code}</code></pre>`)
    .replace(/`([^`]+)`/g, "<code>$1</code>")
    .replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>")
    .replace(/\[([^\]]+)\]\((https?:[^)\s]+)\)/g, '<a href="$2" target="_blank" rel="noreferrer">$1</a>')
    .replace(/\n/g, "<br/>");
}

export function ApprovalCard({ interrupt }: { interrupt: InterruptState }) {
  const { decideApproval, registry } = useRaxor();
  const [busy, setBusy] = useState(false);
  const respond = (decision: string) => {
    setBusy(true);
    void decideApproval(interrupt.approvalId ?? interrupt.id, decision)
      .finally(() => setBusy(false));
  };
  const custom = registry.hitl.get(interrupt.capability ?? "") ?? registry.hitl.get("*");
  if (custom) return <>{custom.render({ interrupt, respond })}</>;
  const toolCall = interrupt.toolCall as any;
  return (
    <div className="rx-approval" role="alertdialog" aria-label="Approval required">
      <div className="rx-approval-title">Approval required</div>
      <div className="rx-approval-body">
        {toolCall?.title ?? interrupt.capability ?? "The agent requests permission"}
        {toolCall?.rawInput ? (
          <pre className="rx-code">{JSON.stringify(toolCall.rawInput, null, 2)}</pre>
        ) : null}
      </div>
      <div className="rx-approval-actions">
        <button disabled={busy} onClick={() => respond("allow_once")}>Allow Once</button>
        <button disabled={busy} onClick={() => respond("always_allow")}>Always Allow</button>
        <button disabled={busy} className="rx-danger" onClick={() => respond("deny")}>Deny</button>
      </div>
    </div>
  );
}

export function ToolCallCard({ toolCall }: { toolCall: ToolCallState }) {
  const { registry } = useRaxor();
  const frontend = registry.frontendTools.get(toolCall.name);
  if (frontend?.render) {
    return <>{frontend.render({ args: toolCall.args, status: toolCall.status, result: toolCall.result })}</>;
  }
  const renderer = registry.renderTools.get(toolCall.name) ?? registry.defaultRenderTool;
  if (renderer) return <>{renderer({ toolCall })}</>;
  // Static generative UI: component registered under the tool name.
  const component = registry.components.get(toolCall.name);
  if (component) return <>{component({ props: toolCall.args ?? {} })}</>;
  return (
    <details className="rx-tool" open={toolCall.status === "running"}>
      <summary>
        {toolCall.name} <span className="rx-tool-status">{toolCall.status}</span>
      </summary>
      {toolCall.argsText ? <pre className="rx-code">{toolCall.argsText}</pre> : null}
      {toolCall.result ? <pre className="rx-code">{toolCall.result}</pre> : null}
    </details>
  );
}

export function MessageView({ message }: { message: RaxorMessage }) {
  return (
    <div className={`rx-message rx-message-${message.role}`}>
      {message.reasoning ? (
        <details className="rx-reasoning"><summary>Reasoning</summary>
          <div>{message.reasoning}</div>
        </details>
      ) : null}
      <div dangerouslySetInnerHTML={{ __html: renderMarkdown(message.content) }} />
    </div>
  );
}

export interface RaxorChatSlots {
  messageView?: (p: { message: RaxorMessage }) => ReactNode;
  input?: () => ReactNode;
  scrollView?: (p: { children: ReactNode }) => ReactNode;
  suggestionView?: (p: { suggestions: string[]; onSelect: (s: string) => void }) => ReactNode;
  welcomeScreen?: () => ReactNode;
  approvalView?: (p: { interrupt: InterruptState }) => ReactNode;
  toolCallView?: (p: { toolCall: ToolCallState }) => ReactNode;
  header?: () => ReactNode;
}

export function RaxorComposer({ placeholder = "Message the agent…" }: { placeholder?: string }) {
  const { runAgent, stopAgent } = useRaxor();
  const { state } = useRaxorAgent();
  const [text, setText] = useState("");
  const running = state.runStatus === "running";
  const submit = () => {
    const prompt = text.trim();
    if (!prompt || running) return;
    setText("");
    void runAgent(prompt);
  };
  return (
    <div className="rx-composer">
      <textarea
        aria-label="Message"
        value={text}
        placeholder={placeholder}
        rows={2}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); submit(); }
        }}
      />
      {running
        ? <button className="rx-stop" onClick={() => void stopAgent()}>Stop</button>
        : <button className="rx-send" onClick={submit} disabled={!text.trim()}>Send</button>}
    </div>
  );
}

/** Base chat surface (CopilotKit CopilotChat pattern). */
export function RaxorChat({ slots = {}, className }: { slots?: RaxorChatSlots; className?: string }) {
  const { state } = useRaxorAgent();
  const { runAgent } = useRaxor();
  const messages = (
    <>
      {state.messages.length === 0 && slots.welcomeScreen ? slots.welcomeScreen() : null}
      {state.messages.map((m) => (
        <React.Fragment key={m.id}>
          {slots.messageView ? slots.messageView({ message: m }) : <MessageView message={m} />}
        </React.Fragment>
      ))}
      {Object.values(state.toolCalls).map((tc) => (
        <React.Fragment key={tc.id}>
          {slots.toolCallView ? slots.toolCallView({ toolCall: tc }) : <ToolCallCard toolCall={tc} />}
        </React.Fragment>
      ))}
      {state.interrupts.map((i) => (
        <React.Fragment key={i.id}>
          {slots.approvalView ? slots.approvalView({ interrupt: i }) : <ApprovalCard interrupt={i} />}
        </React.Fragment>
      ))}
      {state.error ? <div className="rx-error" role="alert">{state.error}</div> : null}
    </>
  );
  return (
    <div className={`rx-chat ${className ?? ""}`}>
      {slots.header ? slots.header() : null}
      {slots.scrollView
        ? slots.scrollView({ children: messages })
        : <div className="rx-scroll">{messages}</div>}
      {state.suggestions.length > 0
        ? (slots.suggestionView
          ? slots.suggestionView({ suggestions: state.suggestions, onSelect: (s) => void runAgent(s) })
          : (
            <div className="rx-suggestions">
              {state.suggestions.map((s) => (
                <button key={s} onClick={() => void runAgent(s)}>{s}</button>
              ))}
            </div>
          ))
        : null}
      {slots.input ? slots.input() : <RaxorComposer />}
    </div>
  );
}

/** Sidebar surface: chat docked right, toggleable (CopilotKit pattern). */
export function RaxorSidebar({ slots, defaultOpen = true }: { slots?: RaxorChatSlots; defaultOpen?: boolean }) {
  const [open, setOpen] = useState(defaultOpen);
  if (!open) return <button className="rx-sidebar-toggle" onClick={() => setOpen(true)}>Open assistant</button>;
  return (
    <aside className="rx-sidebar">
      <button className="rx-sidebar-close" aria-label="Close assistant" onClick={() => setOpen(false)}>×</button>
      <RaxorChat slots={slots} />
    </aside>
  );
}

/** Popup surface: floating launcher + panel (CopilotKit pattern). */
export function RaxorPopup({ slots }: { slots?: RaxorChatSlots }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="rx-popup-root">
      {open ? (
        <div className="rx-popup" role="dialog" aria-label="Assistant">
          <RaxorChat slots={slots} />
        </div>
      ) : null}
      <button className="rx-popup-launcher" aria-expanded={open} onClick={() => setOpen(!open)}>
        {open ? "Close" : "Assistant"}
      </button>
    </div>
  );
}
