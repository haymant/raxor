import React, { useCallback, useEffect, useState } from "react";
import {
  RaxorChat, RaxorProvider, useRaxor, useRaxorAgent, useRaxorSuggestions,
  useRaxorThreads,
} from "@raxor.ai/react";
import "@raxor.ai/react/styles.css";

const SERVER = (import.meta as any).env?.VITE_RAXOR_SERVER ?? "http://127.0.0.1:8787";

const items = (d: any) => (Array.isArray(d) ? d : (d?.items ?? []));

function RightPanel() {
  const { agent } = useRaxor();
  const { state } = useRaxorAgent();
  const [approvals, setApprovals] = useState<any[]>([]);
  const [artifacts, setArtifacts] = useState<any[]>([]);
  const [workflow, setWorkflow] = useState<any>(null);
  const refresh = useCallback(async () => {
    const [a, ar, runs] = await Promise.all([
      agent.rest("/approvals?status=pending").then((r: Response) => r.json()).then(items).catch(() => []),
      agent.rest("/artifacts?limit=20").then((r: Response) => r.json()).then(items).catch(() => []),
      agent.rest("/runs?limit=1").then((r: Response) => r.json()).then(items).catch(() => []),
    ]);
    setApprovals(Array.isArray(a) ? a : []);
    setArtifacts(Array.isArray(ar) ? ar : []);
    const wfId = Array.isArray(runs) ? runs[0]?.workflowId : undefined;
    if (wfId) {
      const snap = await agent.rest(`/workflows/${wfId}/snapshot`)
        .then((r: Response) => r.json()).catch(() => null);
      setWorkflow(snap);
    }
  }, [agent]);
  useEffect(() => {
    void refresh();
    const t = setInterval(() => void refresh(), 5000);
    return () => clearInterval(t);
  }, [refresh, state.runStatus]);

  const plan = (state.sharedState as any)?.plan as any[] | undefined;
  return (
    <aside className="panel">
      <h3>Workflow</h3>
      {workflow?.tokens?.length
        ? workflow.tokens.map((t: any) => (
          <div key={t.id} className="row">
            <span>{t.placeId ?? t.place_id}</span><span>{t.status}</span>
          </div>))
        : <p className="muted">No run yet.</p>}
      {plan?.length ? (
        <>
          <h3>Plan</h3>
          {plan.map((p, i) => (
            <div key={i} className="row"><span>{p.content}</span><span>{p.status}</span></div>
          ))}
        </>
      ) : null}
      <h3>Approvals queue ({approvals.length})</h3>
      {approvals.map((a) => (
        <div key={a.id} className="row"><span>{a.capability}</span><span>{a.status}</span></div>
      ))}
      <h3>Artifacts</h3>
      {artifacts.map((a) => (
        <div key={a.id} className="row">
          <span>{a.filename}</span><span>{a.byteSize ?? a.byte_size} B</span>
        </div>
      ))}
    </aside>
  );
}

function ThreadsRail({ active, onSelect }: { active: string; onSelect: (id: string) => void }) {
  const { threads, createThread, archiveThread } = useRaxorThreads();
  return (
    <nav className="rail" aria-label="Conversations">
      <button onClick={() => void createThread().then((t) => onSelect(t.id))}>
        + New conversation
      </button>
      {threads.filter((t) => !t.archivedAt).map((t) => (
        <div key={t.id} className={`thread ${t.id === active ? "active" : ""}`}>
          <button className="thread-main" onClick={() => onSelect(t.id)}>
            {t.title ?? t.id}
          </button>
          <button aria-label="Archive" onClick={() => void archiveThread(t.id)}>×</button>
        </div>
      ))}
    </nav>
  );
}

function Workspace({ conversationId, onSelect }: { conversationId: string; onSelect: (id: string) => void }) {
  useRaxorSuggestions(["Summarize this workspace", "Run the tests", "Explain the workflow"]);
  return (
    <div className="layout">
      <ThreadsRail active={conversationId} onSelect={onSelect} />
      <main className="centre">
        <RaxorChat slots={{
          welcomeScreen: () => (
            <div className="welcome">
              <h2>RAXOR</h2>
              <p>Ask the agent to work in your workspace. Tool calls and approvals appear inline.</p>
            </div>
          ),
        }} />
      </main>
      <RightPanel />
    </div>
  );
}

export default function App() {
  const [token, setToken] = useState(() => sessionStorage.getItem("raxor-token") ?? "");
  const [draft, setDraft] = useState("");
  const [conversationId, setConversationId] = useState(
    () => localStorage.getItem("raxor-conversation") ?? crypto.randomUUID());
  const select = (id: string) => {
    localStorage.setItem("raxor-conversation", id);
    setConversationId(id);
  };
  if (!token) {
    return (
      <div className="login">
        <h1>RAXOR</h1>
        <p>Paste the bootstrap API key from <code>RAXOR_LAKE_DIR/bootstrap-api-key.txt</code>.
          It is kept in this tab's session storage only, never bundled.</p>
        <input type="password" value={draft} onChange={(e) => setDraft(e.target.value)}
          placeholder="rx_…" aria-label="API key" />
        <button onClick={() => { sessionStorage.setItem("raxor-token", draft); setToken(draft); }}>
          Connect
        </button>
      </div>
    );
  }
  return (
    <RaxorProvider
      key={conversationId}
      url={`${SERVER}/ag-ui`}
      getAccessToken={() => token}
      threadId={conversationId}
      conversationId={conversationId}
    >
      <Workspace conversationId={conversationId} onSelect={select} />
    </RaxorProvider>
  );
}
