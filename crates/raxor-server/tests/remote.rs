use futures_util::{SinkExt, StreamExt};
use serde_json::json;

fn reply_for(req: &serde_json::Value) -> Option<serde_json::Value> {
    let id = req.get("id")?.clone();
    let result = match req["method"].as_str() {
        Some("initialize") => json!({"protocolVersion": 1, "agentCapabilities": {}}),
        Some("session/new") => json!({"sessionId": "remote-1"}),
        Some("session/prompt") => json!({"stopReason": "end_turn"}),
        _ => json!({}),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

#[tokio::test]
async fn remote_ws_roundtrip() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        while let Some(Ok(msg)) = ws.next().await {
            if let tokio_tungstenite::tungstenite::Message::Text(text) = msg {
                let req: serde_json::Value = serde_json::from_str(&text).unwrap();
                if let Some(reply) = reply_for(&req) {
                    ws.send(tokio_tungstenite::tungstenite::Message::Text(
                        reply.to_string().into(),
                    ))
                    .await
                    .unwrap();
                }
            }
        }
    });
    let handle = raxor_server::remote::connect(&format!("ws://{addr}/acp"), Some("test-token"))
        .await
        .unwrap();
    let init = handle
        .request("initialize", json!({"protocolVersion": 1}))
        .await
        .unwrap();
    assert_eq!(init["protocolVersion"], 1);
    let session = handle
        .request("session/new", json!({"cwd": "/tmp"}))
        .await
        .unwrap();
    assert_eq!(session["sessionId"], "remote-1");
}

#[tokio::test]
async fn remote_http_roundtrip() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => break,
            };
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let text = String::from_utf8_lossy(&buf[..n]).to_string();
                let body = text.split("\r\n\r\n").nth(1).unwrap_or("");
                let req: serde_json::Value = serde_json::from_str(body.trim()).unwrap_or(json!({}));
                let reply = reply_for(&req).map(|r| r.to_string()).unwrap_or_default();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    reply.len(), reply);
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    let handle = raxor_server::remote::connect(&format!("http://{addr}/acp"), None)
        .await
        .unwrap();
    let init = handle
        .request("initialize", json!({"protocolVersion": 1}))
        .await
        .unwrap();
    assert_eq!(init["protocolVersion"], 1);
}
