//! OpenCode, which speaks ACP itself (`opencode acp`), behind the adapter.
//!
//! OpenCode runs through the backend every agent that speaks ACP shares
//! ([`crate::wrap`]): what it can do is read from what it advertises, so
//! nothing here describes it.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::adapter::Adapter;
use crate::wrap::{self, WrapBackend, WrapConfig};

/// How OpenCode is run.
#[derive(Clone, Debug)]
pub struct OpenCodeConfig {
    /// The `opencode` program, looked up on `PATH` when not a path.
    pub program: PathBuf,
    /// More arguments for `opencode acp`, after `acp`.
    pub args: Vec<OsString>,
}

impl Default for OpenCodeConfig {
    fn default() -> Self {
        Self {
            program: "opencode".into(),
            args: Vec::new(),
        }
    }
}

impl OpenCodeConfig {
    /// How the backend for agents that speak ACP runs OpenCode.
    pub fn wrap_config(&self) -> WrapConfig {
        let mut args = vec![OsString::from("acp")];
        args.extend(self.args.iter().cloned());
        WrapConfig::new(self.program.clone(), args)
    }
}

/// The ACP Agent for OpenCode. OpenCode is started once first, to learn
/// what it advertises; each session then runs it anew.
pub async fn adapter(config: OpenCodeConfig) -> Result<Adapter<WrapBackend>, crate::acp::Error> {
    let config = config.wrap_config();
    // OpenCode's own method only tells the user to run `opencode auth
    // login` in a terminal.
    let backend = WrapBackend::new(
        wrap::process::Command {
            program: config.program,
            args: config.args,
        },
        config.login_methods,
    )
    .await?
    .without_own_sign_in();
    Ok(Adapter::new(backend))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_is_run_as_opencode_acp_with_its_arguments_after() {
        let config = OpenCodeConfig {
            args: vec!["--print-logs".into()],
            ..OpenCodeConfig::default()
        };
        let wrap = config.wrap_config();
        assert_eq!(wrap.program, PathBuf::from("opencode"));
        assert_eq!(wrap.args, [OsString::from("acp"), "--print-logs".into()]);
        assert!(wrap.login_methods.is_empty());
    }
}
