import React, { useEffect, useMemo, useRef, useState } from "react";
import { useAssistantTool } from "@assistant-ui/react";
import { ShieldAlert } from "lucide-react";

/**
 * C2 frontend tools / interactables in @raxor.ai/ui.
 *
 * The host page registers tools via `<RaxorChat frontendTools={…}/>`;
 * they are declared to the server per run (AG-UI `tools`), the agent
 * calls one by name, and execution happens entirely client-side in
 * the host's handler. Mutating tools require an approval-style
 * confirm before the handler runs; declining returns an error result
 * to the agent instead of executing. Results are recorded as
 * tool-call parts (persisted server-side on the assistant message)
 * and returned to the agent on the follow-up run. There are no
 * client-originated shared-state writes: a frontend tool cannot
 * mutate AG-UI state — its only channel back is its result.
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

function FrontendToolRegistration({ tool, requestConfirm }: {
  tool: RaxorFrontendTool;
  requestConfirm: RequestFrontendConfirm;
}) {
  // Latest handler/render without re-registering on every render.
  const toolRef = useRef(tool);
  toolRef.current = tool;
  const definition = useMemo(() => ({
    toolName: tool.name,
    type: "frontend" as const,
    description: tool.description,
    parameters: (tool.parameters
      ?? { type: "object", properties: {} }) as any,
    execute: async (args: any) => {
      const current = toolRef.current;
      const input = args?.input ?? args ?? {};
      if (current.mutating && !(await requestConfirm(current, input))) {
        return { error: `user declined frontend tool ${current.name}`,
                 declined: true };
      }
      try {
        return await current.handler(input);
      } catch (e: any) {
        return { error: String(e?.message ?? e) };
      }
    },
    ...(tool.render ? {
      render: (props: any) => <>{toolRef.current.render?.(props)}</>,
    } : {}),
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }), [tool.name, tool.description, tool.mutating, requestConfirm]);
  useAssistantTool(definition as any);
  return null;
}

/** Registers all host frontend tools inside the runtime provider. */
export function FrontendTools({ tools, requestConfirm }: {
  tools?: RaxorFrontendTool[];
  requestConfirm: RequestFrontendConfirm;
}) {
  if (!tools?.length) return null;
  return (
    <>
      {tools.map((tool) => (
        <FrontendToolRegistration key={tool.name} tool={tool}
          requestConfirm={requestConfirm} />
      ))}
    </>
  );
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
