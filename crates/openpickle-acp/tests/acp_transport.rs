use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use openpickle_acp::acp::{
    AcpAgent, AcpError, BoxFuture, ImplementationInfo, PromptContext, SessionConfigOption,
    SessionHandle, SessionInfo, SessionSetup, StopReason, error_codes, serve_io,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};
use tokio::task::JoinHandle;
use tokio::time::timeout;

struct MockAgent;

impl AcpAgent for MockAgent {
    fn info(&self) -> ImplementationInfo {
        ImplementationInfo {
            name: "mock".into(),
            title: None,
            version: "0".into(),
        }
    }

    fn capabilities(&self) -> Value {
        json!({ "loadSession": true })
    }

    fn auth_methods(&self) -> Vec<Value> {
        vec![
            json!({ "type": "terminal", "id": "terminal", "name": "Terminal" }),
            json!({ "type": "env_var", "id": "token", "name": "Token" }),
        ]
    }

    fn is_authenticated(&self) -> BoxFuture<'_, bool> {
        unreachable!()
    }

    fn logout(&self) -> BoxFuture<'_, Result<(), AcpError>> {
        Box::pin(async { Ok(()) })
    }

    fn create_session(&self, _: String) -> BoxFuture<'_, Result<SessionSetup, AcpError>> {
        unreachable!()
    }

    fn list_sessions(&self, _: String) -> BoxFuture<'_, Result<Vec<SessionInfo>, AcpError>> {
        unreachable!()
    }

    fn load_session(
        &self,
        session_id: String,
        _: String,
        _: SessionHandle,
    ) -> BoxFuture<'_, Result<SessionSetup, AcpError>> {
        Box::pin(async move {
            Ok(SessionSetup {
                session_id,
                config_options: Vec::new(),
                available_commands: Vec::new(),
            })
        })
    }

    fn set_config_option(
        &self,
        _: String,
        _: String,
        _: String,
    ) -> BoxFuture<'_, Result<Vec<SessionConfigOption>, AcpError>> {
        unreachable!()
    }

    fn prompt(&self, mut ctx: PromptContext) -> BoxFuture<'_, Result<StopReason, AcpError>> {
        Box::pin(async move {
            assert!(
                !*ctx.cancel.borrow(),
                "do not start an already cancelled turn"
            );
            if ctx.text == "wait" {
                ctx.cancel.wait_for(|cancelled| *cancelled).await.unwrap();
                Ok(StopReason::Cancelled)
            } else {
                Ok(StopReason::EndTurn)
            }
        })
    }
}

const DEADLOCK_TIMEOUT: Duration = Duration::from_secs(5);

struct Client {
    writer: DuplexStream,
    reader: Lines<BufReader<DuplexStream>>,
    server: JoinHandle<std::io::Result<()>>,
}

impl Client {
    fn new() -> Self {
        let (writer, server_in) = tokio::io::duplex(4096);
        let (server_out, client_out) = tokio::io::duplex(4096);
        Self {
            writer,
            reader: BufReader::new(client_out).lines(),
            server: tokio::spawn(serve_io(
                Arc::new(MockAgent),
                BufReader::new(server_in),
                server_out,
            )),
        }
    }

    async fn send(&mut self, requests: &[Value]) {
        let lines = requests
            .iter()
            .map(|request| format!("{request}\n"))
            .collect::<String>();
        self.writer.write_all(lines.as_bytes()).await.unwrap();
    }

    async fn responses(&mut self, count: usize) -> HashMap<i64, Value> {
        timeout(DEADLOCK_TIMEOUT, async {
            let mut responses = HashMap::new();
            for _ in 0..count {
                let line = self.reader.next_line().await.unwrap().unwrap();
                let message: Value = serde_json::from_str(&line).unwrap();
                responses.insert(message["id"].as_i64().unwrap(), message);
            }
            responses
        })
        .await
        .expect("ACP requests did not finish")
    }
}

fn request(id: i64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

fn prompt(id: i64, session_id: &str, text: &str) -> Value {
    request(
        id,
        "session/prompt",
        json!({ "sessionId": session_id, "prompt": [{ "type": "text", "text": text }] }),
    )
}

#[tokio::test]
async fn back_to_back_prompt_and_cancel_use_wire_order() {
    let mut client = Client::new();
    client
        .send(&[
            request(
                1,
                "session/prompt",
                json!({ "sessionId": "test", "prompt": null }),
            ),
            prompt(2, "test", "wait"),
            prompt(3, "test", "duplicate"),
            request(4, "session/cancel", json!({ "sessionId": "test" })),
        ])
        .await;
    let messages = client.responses(4).await;
    assert_eq!(messages[&1]["error"]["code"], error_codes::INVALID_PARAMS);
    assert_eq!(messages[&2]["result"]["stopReason"], "cancelled");
    assert_eq!(messages[&3]["error"]["code"], error_codes::INVALID_REQUEST);
    assert_eq!(messages[&4]["result"], json!({}));

    client.send(&[prompt(5, "test", "next turn")]).await;
    assert_eq!(
        client.responses(1).await[&5]["result"]["stopReason"],
        "end_turn"
    );
}

#[tokio::test]
async fn a_reserved_turn_cannot_switch_rooms_or_outlive_logout() {
    let mut client = Client::new();
    client
        .send(&[
            prompt(1, "a", "wait"),
            request(
                2,
                "session/set_model",
                json!({"sessionId":"a", "modelId":"b"}),
            ),
            request(
                3,
                "session/set_config_option",
                json!({"sessionId":"a", "configId":"model", "value":"b"}),
            ),
            request(4, "auth/logout", json!({})),
        ])
        .await;
    let messages = client.responses(4).await;
    assert_eq!(messages[&1]["result"]["stopReason"], "cancelled");
    assert_eq!(messages[&2]["error"]["code"], error_codes::INVALID_REQUEST);
    assert_eq!(messages[&3]["error"]["code"], error_codes::INVALID_REQUEST);
    assert_eq!(messages[&4]["result"], json!({}));
}

#[tokio::test]
async fn close_and_eof_cancel_reserved_prompts() {
    let mut client = Client::new();
    client
        .send(&[
            prompt(1, "closing", "wait"),
            request(2, "session/close", json!({ "sessionId": "closing" })),
        ])
        .await;
    let messages = client.responses(2).await;
    assert_eq!(messages[&1]["result"]["stopReason"], "cancelled");
    assert_eq!(messages[&2]["result"], json!({}));

    client.send(&[prompt(3, "remaining", "wait")]).await;
    client.writer.shutdown().await.unwrap();
    assert_eq!(
        client.responses(1).await[&3]["result"]["stopReason"],
        "cancelled"
    );
    timeout(DEADLOCK_TIMEOUT, client.server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn resume_is_unsupported_but_load_is_available() {
    let mut client = Client::new();
    let params = json!({ "sessionId": "test", "cwd": "/tmp" });
    client
        .send(&[
            request(1, "session/resume", params.clone()),
            request(2, "session/load", params),
        ])
        .await;
    let messages = client.responses(2).await;
    assert_eq!(messages[&1]["error"]["code"], error_codes::METHOD_NOT_FOUND);
    assert_eq!(messages[&2]["result"]["configOptions"], json!([]));
}

#[tokio::test]
async fn terminal_auth_requires_client_capability() {
    let mut client = Client::new();
    client
        .send(&[
            request(1, "initialize", json!({ "protocolVersion": 1 })),
            request(
                2,
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": { "auth": { "terminal": true } },
                }),
            ),
        ])
        .await;
    let messages = client.responses(2).await;
    let methods = |id: i64| messages[&id]["result"]["authMethods"].as_array().unwrap();
    assert_eq!(methods(1).len(), 1);
    assert_eq!(methods(1)[0]["type"], "env_var");
    assert!(methods(2).iter().any(|method| method["type"] == "terminal"));
}
