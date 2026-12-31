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
  "--rx-danger","--rx-header-bg","--rx-panel-bg",
  "--rx-border-soft","--rx-card-border"] as const;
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
  const [regOpen, setRegOpen] = useState(false);
  const [form, setForm] = useState({ id: "", name: "", command: "", args: "" });
  const [discoverPath, setDiscoverPath] = useState("");
  const [notice, setNotice] = useState("");
  const activeApps = apps.filter((a) => (a.status ?? "active") === "active");
  const regCall = async (path: string, init?: any) => {
    const r = await rest(path, init);
    const b = await r.json().catch(() => null);
    if (!r.ok) throw new Error(b?.error ?? `${path} ${r.status}`);
    await loadApps(); return b;
  };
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
      const act = (b.items ?? []).filter((a: any) =>
        (a.status ?? "active") === "active");
      if (act.length && !act.some((a: any) => a.id === appRef.current))
        setAppId(act[0].id);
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
          {activeApps.map((a) => (
            <option key={a.id} value={a.id}>{a.name}</option>))}
        </select>
        <button type="button" onClick={() => setNonce((n) => n + 1)}>
          Reload</button>
        <span className="hint">{tools.length} tools</span>
      </div>
      {!activeApps.length && !error ? (
        <p className="hint">No active MCP apps. Register or discover
          one below, then confirm it (docs/MCP-APPS-HOST.md).</p>
      ) : null}
      <div className="rx-field-surface" data-slot="mcp-registry">
        <button type="button" className="rx-registry-head"
          aria-expanded={regOpen} onClick={() => setRegOpen((o) => !o)}>
          <span className="rx-mono-label">Registry</span>
          <span style={{ flex: 1 }}>MCP tools / apps</span>
          <span className="rx-mono-label">{apps.length}</span>
          <span aria-hidden>{regOpen ? "▾" : "▸"}</span>
        </button>
        {regOpen ? (<div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
          {apps.map((a) => (
            <div key={a.id} className="rx-registry-row"
              data-slot={`mcp-registry-${a.id}`}>
              <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
                <strong style={{ flex: 1 }}>{a.name}</strong>
                <span className="rx-var-chip">{a.status ?? "active"}</span>
                <span className="rx-mono-label">{a.source ?? "env"}</span>
              </div>
              <span className="hint" style={{ wordBreak: "break-all" }}>
                {a.command} {(a.args ?? []).join(" ")}
                {a.commit ? ` · ${String(a.commit).slice(0, 8)}` : ""}
                {a.source_hash ? ` · #${String(a.source_hash).slice(0, 8)}` : ""}
              </span>
              <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                {a.status === "pending_review" ? (
                  <button type="button" className="ghost-btn"
                    aria-label={`Confirm MCP app ${a.id}`}
                    onClick={() => void regCall(
                      `/mcp-apps/${a.id}/confirm`, { method: "POST" })
                      .then(() => setNotice(`${a.id} active`))
                      .catch((e) => setError(String(e.message ?? e)))}>
                    Confirm &amp; activate</button>) : null}
                {a.source !== "env" && a.status === "active" ? (
                  <button type="button" className="ghost-btn"
                    aria-label={`Disable MCP app ${a.id}`}
                    onClick={() => void regCall(`/mcp-apps/${a.id}`,
                      { method: "PATCH", body: JSON.stringify({ status: "disabled" }) })
                      .catch((e) => setError(String(e.message ?? e)))}>
                    Disable</button>) : null}
                {a.source !== "env" && a.status === "disabled" ? (
                  <button type="button" className="ghost-btn"
                    aria-label={`Enable MCP app ${a.id}`}
                    onClick={() => void regCall(`/mcp-apps/${a.id}`,
                      { method: "PATCH", body: JSON.stringify({ status: "active" }) })
                      .catch((e) => setError(String(e.message ?? e)))}>
                    Enable</button>) : null}
                {a.source !== "env" ? (
                  <button type="button" className="ghost-btn"
                    aria-label={`Delete MCP app ${a.id}`}
                    onClick={() => void regCall(`/mcp-apps/${a.id}`,
                      { method: "DELETE" })
                      .catch((e) => setError(String(e.message ?? e)))}>
                    Delete</button>) : null}
              </div>
            </div>))}
          <div className="rx-mono-label">Discover from git repo</div>
          <div style={{ display: "flex", gap: 6 }}>
            <input aria-label="Discover repo path" placeholder="/path/to/repo"
              value={discoverPath} style={{ flex: 1 }}
              onChange={(e) => setDiscoverPath(e.target.value)} />
            <button type="button" className="ghost-btn"
              onClick={() => void regCall("/mcp-apps/discover",
                { method: "POST", body: JSON.stringify({ path: discoverPath }) })
                .then((b) => setNotice(
                  `Discovered ${b.items?.length ?? 0} pending app(s)`))
                .catch((e) => setError(String(e.message ?? e)))}>
              Discover</button>
          </div>
          <div className="rx-mono-label">Register manually</div>
          {(["id", "name", "command", "args"] as const).map((k) => (
            <input key={k} aria-label={`MCP app ${k}`} placeholder={k}
              value={form[k]}
              onChange={(e) => setForm({ ...form, [k]: e.target.value })} />))}
          <button type="button" className="ghost-btn"
            onClick={() => void regCall("/mcp-apps", { method: "POST",
              body: JSON.stringify({ id: form.id, name: form.name || form.id,
                command: form.command,
                args: form.args.split(/\s+/).filter(Boolean) }) })
              .then(() => setNotice(`${form.id} pending_review — confirm to activate`))
              .catch((e) => setError(String(e.message ?? e)))}>
            Register (pending review)</button>
          <p className="hint">Operator commands run with server
            privileges. Discovery/manual registration parks
            pending_review; confirm pins commit/hash and activates.</p>
          {notice ? <p className="hint" role="status">{notice}</p> : null}
        </div>) : null}
      </div>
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
