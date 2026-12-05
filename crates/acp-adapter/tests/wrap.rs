//! An agent that speaks ACP itself, reached through the pass-through.
#![cfg(unix)]

use std::path::Path;
use std::time::Duration;

use acp_adapter::acp::Client;
use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::InitializeRequest;
use acp_adapter::wrap::wrap;

#[tokio::test(flavor = "multi_thread")]
async fn a_wrapped_agent_answers_the_client_itself() {
    let agent = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/wrap/echo-agent");
    let client = Client
        .v1()
        .connect_with(wrap(agent, Vec::<String>::new()), async |cx| {
            let init = cx
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            assert_eq!(
                init.agent_info.map(|info| info.name).as_deref(),
                Some("echo-agent")
            );
            Ok(())
        });
    tokio::time::timeout(Duration::from_secs(20), client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}
