//! Remote ACP transports behind the same AcpHandle interface as stdio.
//! remote-ws (primary): JSON-RPC messages as WebSocket text frames.
//! remote-http (companion): POST each JSON-RPC message; response is a
//! single JSON message or an SSE/NDJSON stream of messages.
//! Dev Tunnel auth: ACP_TUNNEL_TOKEN sent as Bearer + X-Tunnel-Authorization.
//! Remote ACP is an ACP RFD/preview surface; live tunnel tests are gated.
use crate::bridge::AcpHandle;
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;
use tokio::sync::mpsc;

pub async fn connect(url: &str, tunnel_token: Option<&str>) -> anyhow::Result<Arc<AcpHandle>> {
    if url.starts_with("ws://") || url.starts_with("wss://") {
        connect_ws(url, tunnel_token).await
    } else if url.starts_with("http://") || url.starts_with("https://") {
        connect_http(url, tunnel_token).await
    } else {
        anyhow::bail!("unsupported remote ACP URL scheme: {url}")
    }
}

async fn connect_ws(url: &str, tunnel_token: Option<&str>) -> anyhow::Result<Arc<AcpHandle>> {
    let mut request =
        tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(url)
            .map_err(|e| anyhow::anyhow!("bad ws url: {e}"))?;
    if let Some(token) = tunnel_token {
        let headers = request.headers_mut();
        headers.insert(
            "authorization",
            format!("Bearer {token}")
                .parse()
                .map_err(|_| anyhow::anyhow!("bad token"))?,
        );
        headers.insert(
            "x-tunnel-authorization",
            format!("tunnel {token}")
                .parse()
                .map_err(|_| anyhow::anyhow!("bad token"))?,
        );
    }
    let (ws, _resp) = tokio_tungstenite::connect_async(request).await?;
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::channel::<String>(256);
    let handle = AcpHandle::new(tx);
    tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if sink
                .send(tokio_tungstenite::tungstenite::Message::Text(line.into()))
                .await
                .is_err()
            {
                break;
            }
        }
    });
    let reader = handle.clone();
    tokio::spawn(async move {
        while let Some(msg) = stream.next().await {
            match msg {
                Ok(tokio_tungstenite::tungstenite::Message::Text(text)) => {
                    for line in text.lines() {
                        if !line.trim().is_empty() {
                            reader.ingest(line).await;
                        }
                    }
                }
                Ok(tokio_tungstenite::tungstenite::Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
    });
    Ok(handle)
}

async fn connect_http(url: &str, tunnel_token: Option<&str>) -> anyhow::Result<Arc<AcpHandle>> {
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()?;
    let (tx, mut rx) = mpsc::channel::<String>(256);
    let handle = AcpHandle::new(tx);
    let url = url.to_string();
    let token = tunnel_token.map(|t| t.to_string());
    let reader = handle.clone();
    // RAXOR ACP proxy sessions: initialize returns
    // result._meta.raxorProxySessionId; later requests carry
    // it as x-raxor-acp-session, agent->client responses go
    // to {url}/respond. Each message POSTs concurrently:
    // session/prompt streams SSE while permission/fs
    // responses must flow back mid-stream — a sequential
    // writer deadlocks (prompt waits for /respond, /respond
    // waits for prompt stream to end).
    let proxy_session: Arc<tokio::sync::Mutex<Option<String>>> =
        Arc::new(tokio::sync::Mutex::new(None));
    tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            let client = client.clone();
            let url = url.clone();
            let token = token.clone();
            let reader = reader.clone();
            let proxy_session = proxy_session.clone();
            tokio::spawn(async move {
                let parsed: Option<serde_json::Value> = serde_json::from_str(&line).ok();
                let request_id = parsed.as_ref().and_then(|v| v.get("id").cloned());
                let is_response = parsed
                    .as_ref()
                    .map(|v| v.get("method").is_none() && v.get("id").is_some())
                    .unwrap_or(false);
                let sid = proxy_session.lock().await.clone();
                let post_url = if is_response && sid.is_some() {
                    format!("{}/respond", url.trim_end_matches('/'))
                } else {
                    url.clone()
                };
                let mut req = client
                    .post(&post_url)
                    .header("content-type", "application/json")
                    .header("accept", "text/event-stream, application/json")
                    .header("ngrok-skip-browser-warning", "1")
                    .body(line);
                if let Some(t) = &token {
                    req = req
                        .header("authorization", format!("Bearer {t}"))
                        .header("x-tunnel-authorization", format!("tunnel {t}"));
                }
                if let Some(sid) = &sid {
                    req = req.header("x-raxor-acp-session", sid.clone());
                }
                match req.send().await {
                    Ok(mut resp) => {
                        let status = resp.status();
                        let mut buf = String::new();
                        let mut saw_any = false;
                        while let Ok(Some(chunk)) = resp.chunk().await {
                            buf.push_str(&String::from_utf8_lossy(&chunk));
                            while let Some(idx) = buf.find('\n') {
                                let l: String = buf.drain(..=idx).collect();
                                let l = l.trim().trim_start_matches("data:").trim();
                                if !l.is_empty() {
                                    saw_any = true;
                                    capture_proxy_session(&proxy_session, l).await;
                                    reader.ingest(l).await;
                                }
                            }
                        }
                        let rest = buf.trim().trim_start_matches("data:").trim();
                        if !rest.is_empty() {
                            saw_any = true;
                            capture_proxy_session(&proxy_session, rest).await;
                            reader.ingest(rest).await;
                        }
                        if !status.is_success() || !saw_any {
                            tracing::warn!(
                                "remote-http ACP POST {post_url} -> {status}, body seen: {saw_any}"
                            );
                            // Surface as JSON-RPC error instead of
                            // hanging until timeout (e.g. endpoint
                            // missing /acp/v1/<agent> path, 401).
                            if let Some(id) = request_id {
                                let err = serde_json::json!({
                                    "jsonrpc": "2.0", "id": id,
                                    "error": {"code": -32000, "message":
                                        format!("remote ACP endpoint {post_url} returned {status}; check URL ends /acp/v1/<agent> and API key env is set")}
                                });
                                reader.ingest(&err.to_string()).await;
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!("remote-http ACP request failed: {e}");
                    }
                }
            });
        }
    });
    Ok(handle)
}

async fn capture_proxy_session(slot: &Arc<tokio::sync::Mutex<Option<String>>>, line: &str) {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
        if let Some(sid) = v["result"]["_meta"]["raxorProxySessionId"].as_str() {
            *slot.lock().await = Some(sid.to_string());
        }
    }
}
