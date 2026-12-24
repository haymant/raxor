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
(default `http://127.0.0.1:8787`, remembered), `apiKey`, `className`,
`theme`/`defaultTheme`/`onThemeChange` (`"dark" | "light"`),
`defaultOpenDialogs` (popup card dialogs open initially; default
`["connection"]`, auto-closes on connect). There is no sidebar: ACP
service, conversations, workspace, agent, grants, runs, workflow,
artifacts and session activity are draggable/resizable popup dialogs
invoked from header icons.

For a headless integration (own UI, RAXOR transport/store only), use
`@raxor.ai/react` instead. Panels/elements are also exported individually
(`WorkflowPanel`, `ApprovalCard`, `PlanList`, …) for custom shells.

Requires React 19. License: MIT OR Apache-2.0.
