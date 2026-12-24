import React from "react";
import { createRoot } from "react-dom/client";
import { RaxorChat } from "@raxor.ai/ui";
import "@raxor.ai/ui/styles.css";

// Thin web shell: all UI lives in @raxor.ai/ui. Theme via ?theme=dark|light.
const params = new URLSearchParams(location.search);
const theme = params.get("theme");
// Embedded harness (?embed=half): RaxorChat in a half-width,
// right-aligned sub-region — dialogs must clamp to it (B4).
const embedHalf = params.get("embed") === "half";
createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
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
  </React.StrictMode>,
);
