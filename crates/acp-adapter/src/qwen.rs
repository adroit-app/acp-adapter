//! Qwen Code as an ACP agent: `qwen --acp`, behind the adapter as an agent
//! that speaks ACP itself ([`crate::wrap`]).
//!
//! What Qwen Code can do is read from what it advertises, as for any agent
//! that speaks ACP; this module only knows how to start it.
//!
//! ```no_run
//! use acp_adapter::acp::{Client, ConnectTo};
//!
//! # async fn run() -> Result<(), acp_adapter::acp::Error> {
//! let mut config = acp_adapter::qwen::config(["--model", "qwen3-coder-plus"]);
//! // The arguments a client appends to this program's command to sign in.
//! config.login_prefix = Some(Vec::new());
//! let agent = acp_adapter::qwen::adapter(config).await?;
//! Client
//!     .v1()
//!     .connect_with(agent, async |cx| Ok(()))
//!     .await
//! # }
//! ```

use std::ffi::OsString;

use crate::adapter::Adapter;
use crate::wrap::{self, WrapBackend, WrapConfig};

/// The program run, looked up on `PATH`.
pub const PROGRAM: &str = "qwen";

/// The argument that makes Qwen Code speak ACP on its stdio.
pub const ACP_FLAG: &str = "--acp";

/// How Qwen Code is run: `qwen --acp` with `args`, such as `--model`.
/// Set [`WrapConfig::program`] to run another `qwen`.
pub fn config<I, S>(args: I) -> WrapConfig
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    WrapConfig::new(
        PROGRAM,
        std::iter::once(OsString::from(ACP_FLAG)).chain(args.into_iter().map(Into::into)),
    )
}

/// The ACP Agent for the Qwen Code `config` runs.
pub async fn adapter(config: WrapConfig) -> Result<Adapter<WrapBackend>, crate::acp::Error> {
    wrap::adapter(config).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qwen_code_runs_in_its_acp_mode_with_its_own_arguments_after() {
        let config = config(["--model", "qwen3-coder-plus"]);
        assert_eq!(config.program, std::path::PathBuf::from("qwen"));
        assert_eq!(config.args, ["--acp", "--model", "qwen3-coder-plus"]);
        assert!(config.login_prefix.is_none());
    }
}
