//! Agents that already speak ACP, passed through.
//!
//! The agent's own ACP reaches the client unchanged. The state the adapter
//! holds for other agents — the prompt queue and its extension methods,
//! deduplication of resent prompts, steering — is not laid over a wrapped
//! agent yet; a client sees exactly what the agent offers.

use crate::acp::{AcpAgent, AcpAgentConfig};

/// The ACP Agent that runs `program` with `args` and passes its ACP through.
/// Connect it to a client like any other ACP agent.
pub fn wrap<I, S>(program: impl Into<std::path::PathBuf>, args: I) -> AcpAgent
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    AcpAgent::new(AcpAgentConfig::new(program).args(args))
}
