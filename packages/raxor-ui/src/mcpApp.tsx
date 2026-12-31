import React, { useCallback, useEffect, useRef, useState } from "react";
import { type RestFn } from "./elements.js";

/** Thin generic MCP Apps host card (docs/MCP-APPS-HOST.md).
 *  No app-specific code: selector + sandboxed iframe + postMessage
 *  bridge to POST /mcp-apps/{id}/tools/call. */
const CSP =
  "default-src 'none'; script-src 'unsafe-inline'; " +
  "style-src 'unsafe-inline'; img-src data:; connect-src 'none'";

export function withCsp(html: string): string {
  const meta = `<meta http-equiv="Content-Security-Policy" content="${CSP}">`;
  return html.includes("<head>")
    ? html.replace("<head>", `<head>${meta}`)
    : meta + html;
}
export const THEME_VARS = ["--rx-bg","--rx-surface","--rx-text",
  "--rx-muted","--rx-border","--rx-accent","--rx-on-accent",
  "--rx-danger"] as const;
export type McpTheme = "dark" | "light";
export function currentTheme(): McpTheme {
  const t = document.documentElement.dataset.theme;
  if (t === "dark" || t === "light") return t;
  return matchMedia("(prefers-color-scheme: dark)").matches
    ? "dark" : "light";
}
export function themeVars(): Record<string,string> {
  const cs = getComputedStyle(document.documentElement);
  const vars: Record<string,string> = {};
  for (const v of THEME_VARS) {
    const val = cs.getPropertyValue(v).trim();
    if (val) vars[v] = val;
  }
  return vars;
}
/** Initial theme injection: data-theme on <html> + --rx-* snapshot
 *  so first paint matches host; live toggles via postMessage
 *  {type:"raxor:theme",theme,vars} (no iframe reload). */
export function withTheme(html: string, theme: McpTheme,
    vars: Record<string,string>): string {
  const css = Object.entries(vars)
    .filter(([k,v]) => /^--rx-[a-z-]+$/.test(k) && !/[<>{}]/.test(v))
    .map(([k,v]) => `${k}:${v}`).join(";");
  const style = `<style>:root{${css};color-scheme:${theme}}</style>`;
  let out = html.replace(/<html([^>]*)>/i,
    (_m, attrs) => `<html${attrs.replace(/\sdata-theme="[^"]*"/,"")} data-theme="${theme}">`);
  if (!out.includes("data-theme=")) out = style + out;
  return out.includes("<head>")
    ? out.replace("<head>", `<head>${style}`) : style + out;
}
export function isMutatingName(name: string): boolean {
  return !/^(list_|get_|status|search_|read_)/.test(name);
}

export function McpAppPanel({ rest }: { rest: RestFn }) {
  const [apps, setApps] = useState<any[]>([]);
  const [appId, setAppId] = useState("");
  const [html, setHtml] = useState("");
  const [tools, setTools] = useState<any[]>([]);
  const [error, setError] = useState("");
  const [nonce, setNonce] = useState(0);
  const frameRef = useRef<HTMLIFrameElement>(null);
  const appRef = useRef("");
  appRef.current = appId;
  const toolsRef = useRef<any[]>([]);
  toolsRef.current = tools;

  const loadApps = useCallback(async () => {
    try {
      const r = await rest("/mcp-apps");
      const b = await r.json().catch(() => null);
      if (!r.ok) throw new Error(b?.error ?? `mcp-apps ${r.status}`);
      setApps(b.items ?? []);
      if (b.items?.length && !appRef.current) setAppId(b.items[0].id);
    } catch (e: any) { setError(String(e?.message ?? e)); }
  }, [rest]);
  useEffect(() => { void loadApps(); }, [loadApps]);

  const loadUi = useCallback(async () => {
    if (!appId) return;
    setError(""); setHtml("");
    try {
      const r = await rest(`/mcp-apps/${encodeURIComponent(appId)}/ui`);
      const b = await r.json().catch(() => null);
      if (!r.ok) throw new Error(b?.error ?? `ui ${r.status}`);
      setTools(b.tools ?? []);
      setHtml(withTheme(withCsp(b.html ?? ""), currentTheme(), themeVars()));
    } catch (e: any) { setError(String(e?.message ?? e)); }
  }, [rest, appId, nonce]);
  useEffect(() => { void loadUi(); }, [loadUi]);

  useEffect(() => {
    const onMsg = async (e: MessageEvent) => {
      if (e.source !== frameRef.current?.contentWindow) return;
      const m = e.data;
      if (!m || m.method !== "tools/call" || m.id === undefined) return;
      const reply = (payload: any) =>
        frameRef.current?.contentWindow?.postMessage(
          { jsonrpc: "2.0", id: m.id, ...payload }, "*");
      const name = m.params?.name ?? "";
      const mutating = toolsRef.current.find((t) => t.name === name)
        ?.mutating ?? isMutatingName(name);
      if (mutating && !window.confirm(
        `Allow MCP app tool "${name}"? It may change data.`)) {
        reply({ error: { code: -32000, message: "user declined" } });
        return;
      }
      try {
        const r = await rest(
          `/mcp-apps/${encodeURIComponent(appRef.current)}/tools/call`,
          { method: "POST", body: JSON.stringify({
            name, arguments: m.params?.arguments ?? {},
            approved: mutating }) });
        const b = await r.json().catch(() => null);
        if (!r.ok) throw new Error(b?.error ?? `tools/call ${r.status}`);
        reply({ result: b.result });
      } catch (err: any) {
        reply({ error: { code: -32000,
          message: String(err?.message ?? err) } });
      }
    };
    window.addEventListener("message", onMsg);
    return () => window.removeEventListener("message", onMsg);
  }, [rest]);

  const sendTheme = useCallback(() => {
    frameRef.current?.contentWindow?.postMessage(
      { type: "raxor:theme", theme: currentTheme(),
        vars: themeVars() }, "*");
  }, []);
  useEffect(() => {
    const obs = new MutationObserver(sendTheme);
    obs.observe(document.documentElement,
      { attributes: true, attributeFilter: ["data-theme"] });
    return () => obs.disconnect();
  }, [sendTheme]);

  return (
    <div className="rx-dialog-content" aria-label="MCP App">
      <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
        <select aria-label="MCP app" data-slot="mcp-app-selector"
          value={appId} onChange={(e) => setAppId(e.target.value)}>
          {apps.map((a) => (
            <option key={a.id} value={a.id}>{a.name}</option>))}
        </select>
        <button type="button" onClick={() => setNonce((n) => n + 1)}>
          Reload</button>
        <span className="hint">{tools.length} tools</span>
      </div>
      {!apps.length && !error ? (
        <p className="hint">No MCP apps configured. Set
          RAXOR_MCP_APPS_JSON on the server (docs/MCP-APPS-HOST.md).</p>
      ) : null}
      {error ? <p className="hint" role="alert"
        data-slot="mcp-app-error">MCP app unavailable: {error}</p> : null}
      {html ? (
        <iframe ref={frameRef} title="MCP App" data-slot="mcp-app-frame"
          sandbox="allow-scripts" srcDoc={html} onLoad={sendTheme}
          style={{ width: "100%", height: 520, border: 0 }} />
      ) : null}
    </div>
  );
}
