//! What the client does for the agent on the client's side.
//!
//! An ACP v1 client may read and write its files and run terminals for the
//! agent (`fs/*`, `terminal/*`). An agent that speaks ACP itself asks for
//! these; its backend forwards each request through [`ClientSide`], which the
//! front the client connected to answers.

use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::acp::BoxFuture;

/// The client's own file system and terminals, as far as its `initialize`
/// offered them, and the way to ask for them. The default offers nothing.
#[derive(Clone, Default)]
pub struct ClientSide {
    /// The client reads text files (`fs/read_text_file`).
    pub read_text_file: bool,
    /// The client writes text files (`fs/write_text_file`).
    pub write_text_file: bool,
    /// The client runs terminals (`terminal/*`).
    pub terminal: bool,
    calls: Option<mpsc::UnboundedSender<ClientCall>>,
}

impl std::fmt::Debug for ClientSide {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientSide")
            .field("read_text_file", &self.read_text_file)
            .field("write_text_file", &self.write_text_file)
            .field("terminal", &self.terminal)
            .finish_non_exhaustive()
    }
}

/// A request for the client, and where its answer goes.
pub(crate) struct ClientCall {
    pub(crate) method: String,
    pub(crate) params: Value,
    pub(crate) reply: oneshot::Sender<Result<Value, crate::acp::Error>>,
}

impl ClientSide {
    /// A client side whose requests are sent as [`ClientCall`]s on
    /// `calls`, for a front to carry out.
    pub(crate) fn new(
        read_text_file: bool,
        write_text_file: bool,
        terminal: bool,
        calls: mpsc::UnboundedSender<ClientCall>,
    ) -> Self {
        Self {
            read_text_file,
            write_text_file,
            terminal,
            calls: Some(calls),
        }
    }

    /// A client side that offers what it is given but reaches no client:
    /// its calls are refused. For deciding what to forward, as replays of a
    /// translation do, without a connection.
    pub fn offered(read_text_file: bool, write_text_file: bool, terminal: bool) -> Self {
        Self {
            read_text_file,
            write_text_file,
            terminal,
            calls: None,
        }
    }

    /// Whether the client offered `method`.
    pub fn offers(&self, method: &str) -> bool {
        match method {
            "fs/read_text_file" => self.read_text_file,
            "fs/write_text_file" => self.write_text_file,
            _ => self.terminal && method.starts_with("terminal/"),
        }
    }

    /// Asks the client to carry out `method` with `params`, as the agent
    /// asked, and gives the client's result. A method the client did not
    /// offer is refused as not found, without asking it.
    pub fn call(
        &self,
        method: &str,
        params: Value,
    ) -> BoxFuture<'static, Result<Value, crate::acp::Error>> {
        let calls = self.calls.clone().filter(|_| self.offers(method));
        let method = method.to_string();
        Box::pin(async move {
            let Some(calls) = calls else {
                return Err(crate::acp::Error::method_not_found().data(method));
            };
            let (reply, answer) = oneshot::channel();
            calls
                .send(ClientCall {
                    method,
                    params,
                    reply,
                })
                .map_err(|_| crate::acp::Error::internal_error().data("the client went away"))?;
            answer.await.unwrap_or_else(|_| {
                Err(crate::acp::Error::internal_error().data("the client went away"))
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_offers_only_what_it_advertised() {
        let (calls, _) = mpsc::unbounded_channel();
        let side = ClientSide::new(true, false, true, calls);
        assert!(side.offers("fs/read_text_file"));
        assert!(!side.offers("fs/write_text_file"));
        assert!(side.offers("terminal/create"));
        assert!(side.offers("terminal/wait_for_exit"));
        assert!(!side.offers("session/request_permission"));
    }

    #[tokio::test]
    async fn a_method_the_client_did_not_offer_is_refused_without_asking_it() {
        let (calls, mut asked) = mpsc::unbounded_channel();
        let side = ClientSide::new(false, false, false, calls);
        let error = side
            .call("fs/read_text_file", Value::Null)
            .await
            .expect_err("refused");
        assert_eq!(error.code, crate::acp::Error::method_not_found().code);
        assert!(asked.try_recv().is_err());
    }

    #[tokio::test]
    async fn the_default_client_side_offers_nothing() {
        let error = ClientSide::default()
            .call("terminal/create", Value::Null)
            .await
            .expect_err("refused");
        assert_eq!(error.code, crate::acp::Error::method_not_found().code);
    }

    #[tokio::test]
    async fn an_offered_call_carries_the_client_s_answer_back() {
        let (calls, mut asked) = mpsc::unbounded_channel::<ClientCall>();
        let side = ClientSide::new(true, true, true, calls);
        let answering = tokio::spawn(async move {
            let call = asked.recv().await.expect("asked");
            assert_eq!(call.method, "fs/read_text_file");
            let _ = call
                .reply
                .send(Ok(serde_json::json!({ "content": call.params["path"] })));
        });
        let result = side
            .call("fs/read_text_file", serde_json::json!({ "path": "/a" }))
            .await
            .expect("answered");
        answering.await.unwrap();
        assert_eq!(result, serde_json::json!({ "content": "/a" }));
    }
}
