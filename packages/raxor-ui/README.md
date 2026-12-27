# @raxor.ai/ui

Embeddable RAXOR agent-workspace chat: ACP connection dialog, assistant-ui
chat surface, approvals/elicitation, plan/subagents, Petri/DAG workflow
diagram. Talks to a `raxor-server` over AG-UI + REST.

```tsx
import { RaxorChat } from "@raxor.ai/ui";
import "@raxor.ai/ui/styles.css";

export default function Page() {
  return <RaxorChat agentId="support" className="acme-chat" />;
}
```

Props: `agentId`/`profileId` (initial profile), `serverUrl`
(default `http://127.0.0.1:8787`, remembered), `apiKey` (host-supplied
key, never persisted; without it the connection dialog stores the
entered key per its remember-connection checkbox, default on =
localStorage so reload/new tab/restart auto-reconnect — see
`src/persistence.ts` for the tradeoff), `className`,
`theme`/`defaultTheme`/`onThemeChange` (`"dark" | "light"`),
`defaultOpenDialogs` (popup card dialogs open initially; default
`["connection"]`, auto-closes on connect), `frontendTools`
(host-registered client tools, below). There is no sidebar: ACP
service, conversations, workspace, agent, grants, runs, workflow,
artifacts and session activity are draggable/resizable popup dialogs
invoked from header icons.

Frontend tools: register host-page tools the agent can call; they
execute client-side in your handler, mutating tools ask the user to
confirm first, and results are recorded as tool-call parts and
returned to the agent. There are no client-originated shared-state
writes — the result is the only channel back.

```tsx
<RaxorChat frontendTools={[
  { name: "get_host_value", description: "Read the host value",
    parameters: { type: "object", properties: {} },
    handler: () => ({ value: hostValue }) },
  { name: "set_host_value", description: "Set the host value",
    parameters: { type: "object",
      properties: { value: { type: "string" } }, required: ["value"] },
    mutating: true,
    handler: ({ value }) => { setHostValue(value); return { value }; } },
]} />
```

Citations: agents/tools may attach a `raxor.sources` data part
(producer-sent, server-validated); the UI renders a Sources list
with inline `[n]` citation chips. RAXOR never fabricates citations.
Generative UI: agents/tools may attach a `raxor.generative` part —
static allowlist only (`table`, `spec-sheet`, `bar-chart` v1,
server-validated, size-capped); no arbitrary component/HTML.

For a headless integration (own UI, RAXOR transport/store only), use
`@raxor.ai/react` instead. Panels/elements are also exported individually
(`WorkflowPanel`, `ApprovalCard`, `PlanList`, …) for custom shells.

Requires React 19. License: MIT OR Apache-2.0.
