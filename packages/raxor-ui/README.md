# @raxor.ai/ui

Embeddable RAXOR agent-workspace chat: ACP connection panel, assistant-ui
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
`defaultPanelOpen`.

For a headless integration (own UI, RAXOR transport/store only), use
`@raxor.ai/react` instead. Panels/elements are also exported individually
(`WorkflowPanel`, `ApprovalCard`, `PlanList`, …) for custom shells.

Requires React 19. License: MIT OR Apache-2.0.
