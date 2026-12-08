//! Signing in through the adapter with a method the agent runs itself
//! (`authenticate`), as an ACP client sees it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{
    AuthCapabilities, AuthMethod, AuthMethodAgent, AuthMethodTerminal, AuthenticateRequest,
    ClientCapabilities, InitializeRequest, Meta, NewSessionRequest,
};
use acp_adapter::acp::{BoxFuture, Client};
use acp_adapter::adapter::{Adapter, AgentInfo, AgentLink, Backend, Open, Opened};
use serde_json::json;
use tokio::sync::mpsc;

const TIMEOUT: Duration = Duration::from_secs(10);

/// The methods an agent was asked to sign in with, and their `_meta`.
type Asked = Arc<Mutex<Vec<(String, Option<Meta>)>>>;

/// An agent that signs in with `google`, refuses `broken`, and opens a
/// session only once signed in. It also has a terminal login.
#[derive(Clone, Default)]
struct SigningIn {
    asked: Asked,
    signed_in: Arc<Mutex<bool>>,
}

impl Backend for SigningIn {
    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "signing-in".into(),
            title: None,
            version: "0".into(),
            load_session: false,
            image: false,
            embedded_context: false,
            auth_methods: vec![
                AuthMethod::Agent(
                    AuthMethodAgent::new("google", "Log in with Google")
                        .description("A browser opens".to_string())
                        .meta(json!({ "browser": true }).as_object().cloned().unwrap()),
                ),
                AuthMethod::Agent(AuthMethodAgent::new("broken", "Broken")),
                AuthMethod::Terminal(
                    AuthMethodTerminal::new("login", "Log in").args(vec!["--login".to_string()]),
                ),
            ],
            logout: false,
            list_sessions: false,
            set_title: false,
            fork_session: false,
            mcp_servers: true,
        }
    }

    fn authenticate(
        &self,
        method: acp_adapter::acp::v1::schema::AuthMethodId,
        meta: Option<Meta>,
    ) -> BoxFuture<'static, Result<(), acp_adapter::acp::Error>> {
        let method = method.0.to_string();
        self.asked.lock().unwrap().push((method.clone(), meta));
        let signed_in = self.signed_in.clone();
        Box::pin(async move {
            if method == "broken" {
                return Err(acp_adapter::acp::Error::internal_error().data("no browser"));
            }
            *signed_in.lock().unwrap() = true;
            Ok(())
        })
    }

    fn open(&self, _open: Open) -> BoxFuture<'static, Result<Opened, acp_adapter::acp::Error>> {
        let signed_in = *self.signed_in.lock().unwrap();
        let (commands, _) = mpsc::unbounded_channel();
        let (_, received) = mpsc::unbounded_channel();
        Box::pin(async move {
            if !signed_in {
                return Err(acp_adapter::acp::Error::auth_required());
            }
            Ok(Opened {
                link: AgentLink {
                    commands,
                    events: received,
                },
                history: Vec::new(),
                prompts: Vec::new(),
                session_id: None,
                config_options: Vec::new(),
            })
        })
    }
}

async fn run(connection: impl Future<Output = Result<(), acp_adapter::acp::Error>>) {
    tokio::time::timeout(TIMEOUT, connection)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

fn ids(methods: &[AuthMethod]) -> Vec<String> {
    methods
        .iter()
        .map(|method| method.id().0.to_string())
        .collect()
}

#[tokio::test]
async fn the_agent_s_own_methods_are_offered_to_every_client_and_terminal_ones_to_those_that_run_them()
 {
    run(Client
        .v1()
        .connect_with(Adapter::new(SigningIn::default()), async |cx| {
            let init = cx
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            assert_eq!(ids(&init.auth_methods), ["google", "broken"]);
            let AuthMethod::Agent(google) = &init.auth_methods[0] else {
                panic!("an agent method");
            };
            assert_eq!(google.description.as_deref(), Some("A browser opens"));
            Ok(())
        }))
    .await;
    run(Client
        .v1()
        .connect_with(Adapter::new(SigningIn::default()), async |cx| {
            let init = cx
                .send_request(
                    InitializeRequest::new(ProtocolVersion::V1).client_capabilities(
                        ClientCapabilities::new().auth(AuthCapabilities::new().terminal(true)),
                    ),
                )
                .block_task()
                .await?;
            assert_eq!(ids(&init.auth_methods), ["google", "broken", "login"]);
            Ok(())
        }))
    .await;
}

#[tokio::test]
async fn a_client_signs_in_with_the_agent_s_method_and_a_session_then_opens() {
    let agent = SigningIn::default();
    let asked = agent.asked.clone();
    run(Client.v1().connect_with(Adapter::new(agent), async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let refused = cx
            .send_request(NewSessionRequest::new("/work"))
            .block_task()
            .await
            .expect_err("not signed in");
        assert_eq!(refused.code, acp_adapter::acp::Error::auth_required().code);
        let mut meta = Meta::new();
        meta.insert("api-key".into(), json!("k"));
        cx.send_request(AuthenticateRequest::new("google").meta(meta.clone()))
            .block_task()
            .await?;
        cx.send_request(NewSessionRequest::new("/work"))
            .block_task()
            .await?;
        assert_eq!(
            *asked.lock().unwrap(),
            [("google".to_string(), Some(meta))],
            "the method and its _meta reach the agent"
        );
        Ok(())
    }))
    .await;
}

#[tokio::test]
async fn a_failed_sign_in_is_answered_with_the_agent_s_error() {
    run(Client
        .v1()
        .connect_with(Adapter::new(SigningIn::default()), async |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let error = cx
                .send_request(AuthenticateRequest::new("broken"))
                .block_task()
                .await
                .expect_err("refused");
            assert_eq!(error.data, Some(json!("no browser")));
            Ok(())
        }))
    .await;
}

#[tokio::test]
async fn a_method_the_agent_does_not_run_itself_is_refused_without_asking_it() {
    let agent = SigningIn::default();
    let asked = agent.asked.clone();
    run(Client.v1().connect_with(Adapter::new(agent), async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        for method in ["login", "unknown"] {
            let error = cx
                .send_request(AuthenticateRequest::new(method))
                .block_task()
                .await
                .expect_err("refused");
            assert_eq!(
                error.code,
                acp_adapter::acp::Error::invalid_params().code,
                "{method}"
            );
        }
        Ok(())
    }))
    .await;
    assert!(asked.lock().unwrap().is_empty());
}

#[cfg(feature = "v2")]
#[tokio::test]
async fn a_v2_client_is_offered_the_agent_s_methods_and_signs_in_through_auth_login() {
    use acp_adapter::acp::v2::schema as v2;
    let agent = SigningIn::default();
    let asked = agent.asked.clone();
    run(Client.v2().connect_with(Adapter::new(agent), async |cx| {
        let init = cx
            .send_request(v2::InitializeRequest::new(
                ProtocolVersion::V2,
                v2::Implementation::new("test", "0"),
            ))
            .block_task()
            .await?;
        let offered: Vec<String> = init
            .auth_methods
            .iter()
            .map(|method| method.method_id().0.to_string())
            .collect();
        assert_eq!(offered, ["google", "broken"]);
        assert_eq!(
            serde_json::to_value(&init.auth_methods[0]).unwrap()["_meta"],
            json!({ "browser": true }),
            "described as the agent describes it"
        );
        cx.send_request(v2::LoginAuthRequest::new("google"))
            .block_task()
            .await?;
        cx.send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/work")))
            .block_task()
            .await?;
        Ok(())
    }))
    .await;
    assert_eq!(*asked.lock().unwrap(), [("google".to_string(), None)]);
}
