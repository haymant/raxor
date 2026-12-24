import React, { useState } from "react";
import { createRoot } from "react-dom/client";
import { RaxorChat, type RaxorFrontendTool } from "@raxor.ai/ui";
import "@raxor.ai/ui/styles.css";

// Thin web shell: all UI lives in @raxor.ai/ui. Theme via ?theme=dark|light.
const params = new URLSearchParams(location.search);
const theme = params.get("theme");
// Embedded harness (?embed=half): RaxorChat in a half-width,
// right-aligned sub-region — dialogs must clamp to it (B4).
const embedHalf = params.get("embed") === "half";
// Host-page harness (?host=frontend-tools): registers C2 frontend
// tools like a real embedding host — a read tool and a mutating tool
// (confirm required) over host-page state shown above the chat.
const hostTools = params.get("host") === "frontend-tools";

function HostHarness() {
  const [hostValue, setHostValue] = useState("host-value-42");
  const tools: RaxorFrontendTool[] = [
    {
      name: "get_host_value",
      description: "Read the host page's current value.",
      parameters: { type: "object", properties: {} },
      handler: () => ({ value: hostValue }),
    },
    {
      name: "set_host_value",
      description: "Set the host page's value (mutating).",
      parameters: {
        type: "object",
        properties: { value: { type: "string" } },
        required: ["value"],
      },
      mutating: true,
      handler: (args: any) => {
        setHostValue(String(args?.value ?? ""));
        return { value: String(args?.value ?? "") };
      },
    },
  ];
  return (
    <div style={{ height: "100%", display: "flex", flexDirection: "column" }}>
      <div data-testid="host-value">Host value: {hostValue}</div>
      <div style={{ flex: 1, minHeight: 0 }}>
        <RaxorChat
          serverUrl={(import.meta as any).env?.VITE_RAXOR_SERVER}
          frontendTools={tools}
        />
      </div>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    {hostTools ? <HostHarness /> : (
    <div data-embed={embedHalf ? "half" : undefined}
      style={embedHalf
        ? { width: "50vw", height: "100vh", marginLeft: "auto" }
        : { height: "100%" }}>
    <RaxorChat
      serverUrl={(import.meta as any).env?.VITE_RAXOR_SERVER}
      theme={theme === "dark" || theme === "light" ? theme : undefined}
      onThemeChange={(t) => {
        const url = new URL(location.href);
        url.searchParams.set("theme", t);
        history.replaceState(null, "", url);
      }}
    />
    </div>
    )}
  </React.StrictMode>,
);
