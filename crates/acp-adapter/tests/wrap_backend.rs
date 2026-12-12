//! An agent that speaks ACP itself, behind the adapter, as an ACP client
//! sees it: a scripted agent runs in-process over a pipe, and the client
//! talks to the adapter in front of it.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{
    ContentBlock, InitializeRequest, ListSessionsRequest, LoadSessionRequest, NewSessionRequest,
    PromptRequest, ReadTextFileRequest, ReadTextFileResponse, RequestPermissionOutcome,
    RequestPermissionRequest, RequestPermissionResponse, SelectedPermissionOutcome,
    SessionNotification, SessionUpdate, StopReason,
};
use acp_adapter::acp::{Client, ConnectTo};
use acp_adapter::wrap::process::{Launch, Pipe};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

const TIMEOUT: Duration = Duration::from_secs(10);

/// Starts [`scripted`] in-process for each launch, and keeps the methods
/// every launch was sent.
#[derive(Default)]
struct InProcess {
    heard: Heard,
    /// Whether the agent leaves images out of what it advertises.
    no_images: bool,
}

/// The methods the agent was sent, in order.
type Heard = Arc<Mutex<Vec<String>>>;

impl Launch for InProcess {
    fn launch(&self, _cwd: &Path) -> std::io::Result<Pipe> {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        tokio::spawn(scripted(theirs, self.heard.clone(), !self.no_images));
        let (reader, writer) = tokio::io::split(ours);
        Ok(Pipe {
            reader: Box::new(reader),
            writer: Box::new(writer),
            child: None,
        })
    }
}

/// An ACP agent that answers a prompt by what it says:
///
/// - `read`: reads `/work/a.rs` through the client and says what it read;
/// - `ask`: asks permission to run `ls` and says the option picked;
/// - `settle`: asks the same, and cancels its request itself when its model
///   is next set, as an agent does with a question settled elsewhere; then
///   says how the request was answered;
/// - `wait`: runs until cancelled;
/// - `exit`: ends the agent without answering;
/// - `blocks`: says the type of each block of the prompt, an image's with its
///   mime type and data;
/// - anything else: says it back, then how much context it used.
///
/// Loading `fake-1` replays a prompt, an answer and the title `Earlier`;
/// forking any session gives `fake-1` as the copy.
/// Its one config option is its model, `small` or `large`. It advertises
/// images in prompts when `images` says so.
async fn scripted(pipe: DuplexStream, heard: Heard, images: bool) {
    let (reader, mut writer) = tokio::io::split(pipe);
    let mut lines = BufReader::new(reader).lines();
    let mut turn: Option<Value> = None;
    // A `settle` permission request still open.
    let mut settling = false;
    let mut out = Vec::<Value>::new();
    let say = |text: &str| {
        json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "fake-1",
            "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } } } })
    };
    let end = |id: &Value, stop: &str| json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": stop } });
    while let Ok(Some(line)) = lines.next_line().await {
        let message: Value = serde_json::from_str(&line).unwrap();
        if let Some(method) = message["method"].as_str() {
            heard.lock().unwrap().push(method.to_string());
        }
        let id = message["id"].clone();
        let params = &message["params"];
        match message["method"].as_str() {
            Some("initialize") => out.push(json!({ "jsonrpc": "2.0", "id": id, "result": {
                "protocolVersion": 1,
                "agentInfo": { "name": "fake-agent", "title": "Fake Agent", "version": "1" },
                "agentCapabilities": {
                    "loadSession": true,
                    "promptCapabilities": { "image": images },
                    "sessionCapabilities": { "list": {}, "close": {}, "fork": {} },
                },
            } })),
            Some("session/new") => out.push(json!({ "jsonrpc": "2.0", "id": id, "result": {
                "sessionId": "fake-1", "configOptions": [model("small")],
            } })),
            // Its copy of any session is `fake-1`.
            Some("session/fork") => out.push(json!({ "jsonrpc": "2.0", "id": id, "result": {
                "sessionId": "fake-1", "configOptions": [model("small")],
            } })),
            Some("session/set_config_option") if settling => {
                settling = false;
                out.push(json!({ "jsonrpc": "2.0", "method": "$/cancel_request",
                    "params": { "requestId": "settle" } }));
                out.push(json!({ "jsonrpc": "2.0", "id": id,
                    "result": { "configOptions": [model("small")] } }));
            }
            Some("session/set_config_option") => match params["value"].as_str() {
                Some(value @ ("small" | "large")) => out.push(json!({ "jsonrpc": "2.0", "id": id,
                    "result": { "configOptions": [model(value)] } })),
                _ => out.push(json!({ "jsonrpc": "2.0", "id": id,
                    "error": { "code": -32602, "message": "Invalid params" } })),
            },
            Some("session/load") => {
                for (kind, text) in [
                    ("user_message_chunk", "Fix it"),
                    ("agent_message_chunk", "Fixed."),
                ] {
                    out.push(json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
                        "sessionId": "fake-1",
                        "update": { "sessionUpdate": kind, "content": { "type": "text", "text": text } },
                    } }));
                }
                out.push(
                    json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
                    "sessionId": "fake-1",
                    "update": { "sessionUpdate": "session_info_update", "title": "Earlier" },
                } }),
                );
                out.push(json!({ "jsonrpc": "2.0", "id": id, "result": null }));
            }
            Some("session/list") => out.push(json!({ "jsonrpc": "2.0", "id": id, "result": {
                "sessions": [{ "sessionId": "fake-0", "cwd": "/work", "title": "Earlier" }],
            } })),
            Some("session/prompt") => {
                let text = params["prompt"][0]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                match text.as_str() {
                    "read" => out.push(json!({ "jsonrpc": "2.0", "id": "read", "method": "fs/read_text_file",
                        "params": { "sessionId": "fake-1", "path": "/work/a.rs" } })),
                    "ask" => out.push(json!({ "jsonrpc": "2.0", "id": "ask", "method": "session/request_permission",
                        "params": {
                            "sessionId": "fake-1",
                            "toolCall": { "toolCallId": "t1", "title": "Run ls", "kind": "execute" },
                            "options": [
                                { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
                                { "optionId": "reject", "name": "Reject", "kind": "reject_once" },
                            ],
                        } })),
                    "settle" => {
                        settling = true;
                        out.push(json!({ "jsonrpc": "2.0", "id": "settle", "method": "session/request_permission",
                            "params": {
                                "sessionId": "fake-1",
                                "toolCall": { "toolCallId": "t1", "title": "Run ls", "kind": "execute" },
                                "options": [{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }],
                            } }));
                    }
                    "wait" => {}
                    "exit" => return,
                    "blocks" => {
                        let blocks: Vec<String> = params["prompt"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|block| match block["type"].as_str() {
                                Some("image") => format!(
                                    "image {} {}",
                                    block["mimeType"].as_str().unwrap_or("?"),
                                    block["data"].as_str().unwrap_or("?")
                                ),
                                kind => kind.unwrap_or("?").to_string(),
                            })
                            .collect();
                        out.push(say(&format!("blocks: {}", blocks.join(", "))));
                        out.push(end(&id, "end_turn"));
                        flush(&mut writer, &mut out).await;
                        continue;
                    }
                    _ => {
                        out.push(say(&format!("echo: {text}")));
                        out.push(json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
                            "sessionId": "fake-1",
                            "update": { "sessionUpdate": "usage_update", "used": 1200, "size": 200000 },
                        } }));
                        out.push(end(&id, "end_turn"));
                        turn = None;
                        flush(&mut writer, &mut out).await;
                        continue;
                    }
                }
                turn = Some(id);
            }
            Some("session/cancel") => {
                if let Some(id) = turn.take() {
                    out.push(end(&id, "cancelled"));
                }
            }
            Some(_) => {}
            None if id == "read" => {
                out.push(say(&format!(
                    "read: {}",
                    message["result"]["content"].as_str().unwrap_or("?")
                )));
                if let Some(id) = turn.take() {
                    out.push(end(&id, "end_turn"));
                }
            }
            None if id == "ask" => {
                let picked = message["result"]["outcome"]["optionId"]
                    .as_str()
                    .unwrap_or("cancelled");
                out.push(say(&format!("answered: {picked}")));
                if let Some(id) = turn.take() {
                    out.push(end(&id, "end_turn"));
                }
            }
            None if id == "settle" => {
                let outcome = message["result"]["outcome"]["outcome"]
                    .as_str()
                    .unwrap_or("?");
                out.push(say(&format!("settled: {outcome}")));
                if let Some(id) = turn.take() {
                    out.push(end(&id, "end_turn"));
                }
            }
            None => {}
        }
        flush(&mut writer, &mut out).await;
    }
}

/// The scripted agent's model option, set to `current`.
fn model(current: &str) -> Value {
    json!({ "id": "model", "name": "Model", "category": "model", "type": "select",
        "currentValue": current,
        "options": [{ "value": "small", "name": "Small" }, { "value": "large", "name": "Large" }] })
}

async fn flush(writer: &mut tokio::io::WriteHalf<DuplexStream>, out: &mut Vec<Value>) {
    for message in out.drain(..) {
        let _ = writer.write_all(format!("{message}\n").as_bytes()).await;
    }
    let _ = writer.flush().await;
}

async fn adapter() -> impl ConnectTo<Client> {
    hearing().await.0
}

/// The adapter, and what its agent was sent.
async fn hearing() -> (impl ConnectTo<Client>, Heard) {
    let launch = InProcess::default();
    let heard = launch.heard.clone();
    let agent = acp_adapter::wrap::adapter_with(launch, Vec::new())
        .await
        .expect("the agent described itself");
    (agent, heard)
}

fn initialize(capabilities: Value) -> InitializeRequest {
    serde_json::from_value(json!({ "protocolVersion": 1, "clientCapabilities": capabilities }))
        .unwrap()
}

fn text(update: &SessionUpdate) -> Option<String> {
    match update {
        SessionUpdate::AgentMessageChunk(chunk) | SessionUpdate::UserMessageChunk(chunk) => {
            match &chunk.content {
                ContentBlock::Text(text) => Some(text.text.clone()),
                _ => None,
            }
        }
        _ => None,
    }
}

type Seen = Arc<Mutex<Vec<SessionNotification>>>;

fn texts(seen: &Seen) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .filter_map(|notification| text(&notification.update))
        .collect()
}

fn titles(seen: &Seen) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .filter_map(|notification| match &notification.update {
            SessionUpdate::SessionInfoUpdate(info) => serde_json::to_value(info).unwrap()["title"]
                .as_str()
                .map(str::to_string),
            _ => None,
        })
        .collect()
}

async fn run(connection: impl Future<Output = Result<(), acp_adapter::acp::Error>>) {
    tokio::time::timeout(TIMEOUT, connection)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[tokio::test]
async fn the_client_is_told_what_the_agent_advertises() {
    let agent = adapter().await;
    run(Client.v1().connect_with(agent, async |cx| {
        let init = cx
            .send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let info = init.agent_info.expect("described");
        assert_eq!(info.title.as_deref(), Some("Fake Agent (acp-adapter)"));
        let capabilities = serde_json::to_value(&init.agent_capabilities).unwrap();
        assert_eq!(capabilities["loadSession"], true);
        assert_eq!(capabilities["promptCapabilities"]["image"], true);
        assert_eq!(capabilities["promptCapabilities"]["embeddedContext"], false);
        assert!(capabilities["sessionCapabilities"]["list"].is_object());
        Ok(())
    }))
    .await;
}

#[tokio::test]
async fn a_prompt_runs_on_the_agent_and_its_words_reach_the_client_with_message_ids() {
    let agent = adapter().await;
    let seen: Seen = Arc::default();
    let updates = seen.clone();
    run(Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                updates.lock().unwrap().push(notification);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(agent, async |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new("/work"))
                .block_task()
                .await?;
            assert_eq!(session.session_id.0.as_ref(), "fake-1");
            let response = cx
                .send_request(PromptRequest::new(session.session_id, vec!["hello".into()]))
                .block_task()
                .await?;
            assert_eq!(response.stop_reason, StopReason::EndTurn);
            Ok(())
        }))
    .await;
    assert_eq!(texts(&seen), ["echo: hello"]);
    assert_eq!(titles(&seen), ["hello"], "titled by its first prompt");
    let seen = seen.lock().unwrap();
    assert!(seen.iter().any(|notification| matches!(
        &notification.update,
        SessionUpdate::AgentMessageChunk(chunk) if chunk.message_id.is_some()
    )));
    assert!(
        seen.iter()
            .any(|notification| matches!(notification.update, SessionUpdate::UsageUpdate(_)))
    );
}

#[tokio::test]
async fn the_agent_reads_a_file_through_the_client_that_offered_to() {
    let agent = adapter().await;
    let seen: Seen = Arc::default();
    let updates = seen.clone();
    run(Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                updates.lock().unwrap().push(notification);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: ReadTextFileRequest, responder, _cx| {
                assert_eq!(request.path, Path::new("/work/a.rs"));
                responder.respond(ReadTextFileResponse::new("fn a() {}"))
            },
            acp_adapter::acp::on_receive_request!(),
        )
        .connect_with(agent, async |cx| {
            cx.send_request(initialize(json!({ "fs": { "readTextFile": true } })))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new("/work"))
                .block_task()
                .await?;
            let response = cx
                .send_request(PromptRequest::new(session.session_id, vec!["read".into()]))
                .block_task()
                .await?;
            assert_eq!(response.stop_reason, StopReason::EndTurn);
            Ok(())
        }))
    .await;
    assert_eq!(texts(&seen), ["read: fn a() {}"]);
}

#[tokio::test]
async fn the_agent_s_permission_request_reaches_the_client_and_its_answer_the_agent() {
    let agent = adapter().await;
    let seen: Seen = Arc::default();
    let updates = seen.clone();
    run(Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                updates.lock().unwrap().push(notification);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _cx| {
                assert_eq!(request.tool_call.fields.title.as_deref(), Some("Run ls"));
                responder.respond(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("allow")),
                ))
            },
            acp_adapter::acp::on_receive_request!(),
        )
        .connect_with(agent, async |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new("/work"))
                .block_task()
                .await?;
            cx.send_request(PromptRequest::new(session.session_id, vec!["ask".into()]))
                .block_task()
                .await?;
            Ok(())
        }))
    .await;
    assert_eq!(texts(&seen), ["answered: allow"]);
}

#[tokio::test]
async fn a_permission_request_the_agent_cancels_is_withdrawn_from_the_client() {
    use acp_adapter::acp::v1::schema::SetSessionConfigOptionRequest;
    let agent = adapter().await;
    let seen: Seen = Arc::default();
    let updates = seen.clone();
    // The id of the permission request as it arrived, then as it was
    // withdrawn.
    let (asked, mut arrived) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (withdrawn, mut cancelled) = tokio::sync::mpsc::unbounded_channel::<String>();
    run(Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                updates.lock().unwrap().push(notification);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .on_receive_request(
            async move |_request: RequestPermissionRequest, responder, _cx| {
                let id = responder.id().to_string();
                let cancellation = responder.cancellation();
                let withdrawn = withdrawn.clone();
                let seen = id.clone();
                tokio::spawn(async move {
                    cancellation.cancelled().await;
                    let _ = withdrawn.send(seen);
                    let _ = responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Cancelled,
                    ));
                });
                let _ = asked.send(id);
                Ok(())
            },
            acp_adapter::acp::on_receive_request!(),
        )
        .connect_with(agent, async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new("/work"))
                .block_task()
                .await?;
            let turn = cx.send_request(PromptRequest::new(
                session.session_id.clone(),
                vec!["settle".into()],
            ));
            let id = arrived.recv().await.expect("the permission was asked");
            cx.send_request(SetSessionConfigOptionRequest::new(
                session.session_id,
                "model",
                "small",
            ))
            .block_task()
            .await?;
            assert_eq!(turn.block_task().await?.stop_reason, StopReason::EndTurn);
            assert_eq!(cancelled.recv().await, Some(id));
            Ok(())
        }))
    .await;
    assert_eq!(texts(&seen), ["settled: cancelled"]);
}

#[tokio::test]
async fn a_prompt_asked_to_arrive_now_is_held_and_interrupts_nothing() {
    use acp_adapter::acp::v1::schema::CancelNotification;
    use acp_adapter::adapter::agent::Delivery;
    use acp_adapter::adapter::ext::QueueListRequest;
    let (agent, heard) = hearing().await;
    run(Client.v1().connect_with(agent, async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let session = cx
            .send_request(NewSessionRequest::new("/work"))
            .block_task()
            .await?;
        let id = session.session_id;
        let waiting = cx
            .send_request(PromptRequest::new(id.clone(), vec!["wait".into()]))
            .block_task();
        let now: PromptRequest = serde_json::from_value(json!({
            "sessionId": id.0,
            "prompt": [{ "type": "text", "text": "instead" }],
            "_meta": { "acpAdapter": { "delivery": "now" } },
        }))
        .unwrap();
        let held = cx.send_request(now).block_task();
        let listed = loop {
            let listed = cx
                .send_request(QueueListRequest {
                    session_id: id.clone(),
                })
                .block_task()
                .await?;
            if !listed.prompts.is_empty() {
                break listed;
            }
            tokio::task::yield_now().await;
        };
        assert_eq!(listed.prompts.len(), 1);
        assert_eq!(listed.prompts[0].delivery, Delivery::Later);
        cx.send_notification(CancelNotification::new(id))?;
        let (waited, held) = futures::join!(waiting, held);
        assert_eq!(waited?.stop_reason, StopReason::Cancelled);
        assert_eq!(held?.stop_reason, StopReason::Cancelled);
        Ok(())
    }))
    .await;
    let heard = heard.lock().unwrap();
    let prompts = heard
        .iter()
        .filter(|method| *method == "session/prompt")
        .count();
    assert_eq!(prompts, 1, "the held prompt never reached the agent");
}

#[tokio::test]
async fn prompts_held_or_sent_after_the_agent_ended_fail_instead_of_waiting() {
    let agent = adapter().await;
    run(Client.v1().connect_with(agent, async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let session = cx
            .send_request(NewSessionRequest::new("/work"))
            .block_task()
            .await?;
        let exiting = cx
            .send_request(PromptRequest::new(
                session.session_id.clone(),
                vec!["exit".into()],
            ))
            .block_task();
        let held = cx
            .send_request(PromptRequest::new(
                session.session_id.clone(),
                vec!["held".into()],
            ))
            .block_task();
        let (exited, held) = futures::join!(exiting, held);
        assert!(exited.is_err(), "the agent ended during the turn");
        let error = held.expect_err("the held prompt has no agent to run on");
        assert_eq!(error.data, Some(json!("the agent has ended")));
        let later = cx
            .send_request(PromptRequest::new(session.session_id, vec!["later".into()]))
            .block_task()
            .await;
        let error = later.expect_err("a later prompt has no agent to run on");
        assert_eq!(error.data, Some(json!("the agent has ended")));
        Ok(())
    }))
    .await;
}

#[tokio::test]
async fn a_loaded_session_replays_the_agent_s_history_and_title() {
    let agent = adapter().await;
    let seen: Seen = Arc::default();
    let updates = seen.clone();
    run(Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                updates.lock().unwrap().push(notification);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(agent, async |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            cx.send_request(LoadSessionRequest::new("fake-1", "/work"))
                .block_task()
                .await?;
            // The title comes after the history, on the session's link.
            let prompt = cx
                .send_request(PromptRequest::new("fake-1", vec!["again".into()]))
                .block_task()
                .await?;
            assert_eq!(prompt.stop_reason, StopReason::EndTurn);
            Ok(())
        }))
    .await;
    assert_eq!(texts(&seen), ["Fix it", "Fixed.", "echo: again"]);
    assert_eq!(titles(&seen), ["Earlier"], "the agent's title stands");
}

#[cfg(feature = "session-fork")]
#[tokio::test]
async fn a_fork_is_the_agent_s_copy_with_the_history_it_loads() {
    use acp_adapter::acp::v1::schema::ForkSessionRequest;
    let (agent, heard) = hearing().await;
    let seen: Seen = Arc::default();
    let updates = seen.clone();
    run(Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                updates.lock().unwrap().push(notification);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(agent, async |cx| {
            let init = cx
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            assert!(init.agent_capabilities.session_capabilities.fork.is_some());
            let fork = cx
                .send_request(ForkSessionRequest::new("fake-0", "/work"))
                .block_task()
                .await?;
            assert_eq!(fork.session_id.0.as_ref(), "fake-1");
            cx.send_request(PromptRequest::new(fork.session_id, vec!["again".into()]))
                .block_task()
                .await?;
            Ok(())
        }))
    .await;
    assert_eq!(texts(&seen), ["Fix it", "Fixed.", "echo: again"]);
    let heard = heard.lock().unwrap().clone();
    let session: Vec<&str> = heard
        .iter()
        .map(String::as_str)
        .filter(|method| method.starts_with("session/"))
        .collect();
    assert_eq!(
        session[..3],
        ["session/fork", "session/load", "session/prompt"],
        "{heard:?}"
    );
}

#[tokio::test]
async fn the_agent_s_sessions_are_listed() {
    let agent = adapter().await;
    run(Client.v1().connect_with(agent, async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let listed = cx
            .send_request(ListSessionsRequest::new())
            .block_task()
            .await?;
        assert_eq!(listed.sessions.len(), 1);
        assert_eq!(listed.sessions[0].session_id.0.as_ref(), "fake-0");
        Ok(())
    }))
    .await;
}

#[cfg(feature = "v2")]
#[tokio::test]
async fn a_v2_client_sees_the_agent_s_words_under_a_message_id() {
    use acp_adapter::acp::v2::schema as v2;
    let agent = adapter().await;
    let (said, mut heard) = tokio::sync::mpsc::unbounded_channel::<Value>();
    run(Client
        .v2()
        .on_receive_notification(
            async move |notification: v2::UpdateSessionNotification, _cx| {
                let _ = said.send(serde_json::to_value(&notification.update).unwrap());
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(agent, async move |cx| {
            cx.send_request(v2::InitializeRequest::new(
                ProtocolVersion::V2,
                v2::Implementation::new("test", "0"),
            ))
            .block_task()
            .await?;
            let session = cx
                .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/work")))
                .block_task()
                .await?;
            cx.send_request(v2::PromptRequest::new(
                session.session_id,
                vec![v2::ContentBlock::from("hello".to_string())],
            ))
            .block_task()
            .await?;
            // A v2 prompt is answered when taken; its words follow.
            while let Some(update) = heard.recv().await {
                if update["sessionUpdate"] == "agent_message_chunk" {
                    assert_eq!(update["content"]["text"], "echo: hello");
                    assert!(update["messageId"].is_string(), "{update}");
                    break;
                }
            }
            Ok(())
        }))
    .await;
}

#[tokio::test]
async fn the_agent_s_config_options_reach_the_client_and_its_choice_the_agent() {
    use acp_adapter::acp::v1::schema::SetSessionConfigOptionRequest;
    let agent = adapter().await;
    run(Client.v1().connect_with(agent, async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let session = cx
            .send_request(NewSessionRequest::new("/work"))
            .block_task()
            .await?;
        let options = serde_json::to_value(session.config_options.expect("options")).unwrap();
        assert_eq!(options, json!([model("small")]));
        let set = cx
            .send_request(SetSessionConfigOptionRequest::new(
                session.session_id.clone(),
                "model",
                "large",
            ))
            .block_task()
            .await?;
        assert_eq!(
            serde_json::to_value(set.config_options).unwrap(),
            json!([model("large")])
        );
        let refused = cx
            .send_request(SetSessionConfigOptionRequest::new(
                session.session_id,
                "model",
                "huge",
            ))
            .block_task()
            .await
            .expect_err("the agent refuses a value it does not offer");
        assert_eq!(refused.code, acp_adapter::acp::Error::invalid_params().code);
        Ok(())
    }))
    .await;
}

#[cfg(feature = "v2")]
#[tokio::test]
async fn a_session_the_client_closes_is_closed_on_the_agent() {
    use acp_adapter::acp::v2::schema as v2;
    let (agent, heard) = hearing().await;
    run(Client.v2().connect_with(agent, async |cx| {
        cx.send_request(v2::InitializeRequest::new(
            ProtocolVersion::V2,
            v2::Implementation::new("test", "0"),
        ))
        .block_task()
        .await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/work")))
            .block_task()
            .await?;
        cx.send_request(v2::CloseSessionRequest::new(session.session_id))
            .block_task()
            .await?;
        Ok(())
    }))
    .await;
    let closed = async {
        while !heard
            .lock()
            .unwrap()
            .iter()
            .any(|method| method == "session/close")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(TIMEOUT, closed)
        .await
        .expect("the agent was not asked to close the session");
}

/// What the agent, advertising images or not, says of a prompt that links
/// to an image file holding the bytes a PNG begins with.
async fn blocks_of_a_prompt_linking_an_image(no_images: bool) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shot.png");
    std::fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
    // A file URI names a Windows path by its drive: `file:///C:/…`.
    let path = path.to_str().unwrap().replace('\\', "/");
    let slash = if path.starts_with('/') { "" } else { "/" };
    let link: ContentBlock = serde_json::from_value(json!({
        "type": "resource_link", "name": "shot.png",
        "uri": format!("file://{slash}{path}"), "mimeType": "image/png",
    }))
    .unwrap();
    let launch = InProcess {
        no_images,
        ..InProcess::default()
    };
    let agent = acp_adapter::wrap::adapter_with(launch, Vec::new())
        .await
        .expect("the agent described itself");
    let seen: Seen = Arc::default();
    let updates = seen.clone();
    run(Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                updates.lock().unwrap().push(notification);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(agent, async |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new("/work"))
                .block_task()
                .await?;
            cx.send_request(PromptRequest::new(
                session.session_id,
                vec!["blocks".into(), link],
            ))
            .block_task()
            .await?;
            Ok(())
        }))
    .await;
    texts(&seen)
}

#[tokio::test]
async fn an_agent_that_takes_images_is_given_the_image_a_prompt_links_to() {
    assert_eq!(
        blocks_of_a_prompt_linking_an_image(false).await,
        ["blocks: text, image image/png iVBORw0KGgo="]
    );
}

#[tokio::test]
async fn an_agent_that_takes_no_images_keeps_the_link_to_the_image() {
    assert_eq!(
        blocks_of_a_prompt_linking_an_image(true).await,
        ["blocks: text, resource_link"]
    );
}
