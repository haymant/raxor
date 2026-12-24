import React from "react";
import { createRoot } from "react-dom/client";
import { RaxorChat } from "@raxor.ai/ui";
import "@raxor.ai/ui/styles.css";

// Thin web shell: all UI lives in @raxor.ai/ui. Theme via ?theme=dark|light.
const theme = new URLSearchParams(location.search).get("theme");
createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <RaxorChat
      serverUrl={(import.meta as any).env?.VITE_RAXOR_SERVER}
      theme={theme === "dark" || theme === "light" ? theme : undefined}
      onThemeChange={(t) => {
        const url = new URL(location.href);
        url.searchParams.set("theme", t);
        history.replaceState(null, "", url);
      }}
    />
  </React.StrictMode>,
);
