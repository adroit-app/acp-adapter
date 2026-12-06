//! Gemini CLI as an ACP agent, through its own ACP mode.
//!
//! Gemini CLI speaks ACP itself, so [`adapter`] runs it behind the adapter
//! as [`crate::wrap`] runs any agent that speaks ACP: what it can do is read
//! from what it advertises, and the adapter fills in what it lacks.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::adapter::Adapter;
use crate::wrap::{self, WrapBackend, WrapConfig};

/// The argument that makes Gemini CLI speak ACP on its stdio. Gemini CLI
/// 0.47 still takes `--experimental-acp` too, as deprecated.
pub const ACP_FLAG: &str = "--acp";

/// How Gemini CLI is run.
#[derive(Clone, Debug)]
pub struct GeminiConfig {
    /// The `gemini` program, looked up on `PATH` when not a path.
    pub program: PathBuf,
    /// More arguments for Gemini CLI, after the one that makes it speak
    /// ACP, such as `--model <model>`.
    pub args: Vec<OsString>,
    /// The environment every `gemini` the adapter starts runs with, over the
    /// inherited one.
    pub env: crate::command::Env,
}

impl Default for GeminiConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl GeminiConfig {
    /// Runs `gemini` from `PATH`.
    pub fn new() -> Self {
        Self {
            program: PathBuf::from("gemini"),
            args: Vec::new(),
            env: Vec::new(),
        }
    }

    /// How the generic backend runs it.
    pub fn wrap_config(&self) -> WrapConfig {
        let mut config = WrapConfig::new(
            &self.program,
            std::iter::once(OsString::from(ACP_FLAG)).chain(self.args.iter().cloned()),
        );
        config.env = self.env.clone();
        config
    }
}

/// The ACP Agent for Gemini CLI run as `config` says. Gemini CLI is started
/// once first, to learn what it advertises; each session then runs it anew.
pub async fn adapter(config: GeminiConfig) -> Result<Adapter<WrapBackend>, crate::acp::Error> {
    wrap::adapter(config.wrap_config()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_runs_in_its_acp_mode_with_the_arguments_given_after() {
        let mut config = GeminiConfig::new();
        config.args = vec!["--model".into(), "gemini-2.5-pro".into()];
        let wrap = config.wrap_config();
        assert_eq!(wrap.program, PathBuf::from("gemini"));
        assert_eq!(wrap.args, [ACP_FLAG, "--model", "gemini-2.5-pro"]);
        assert!(wrap.login_methods.is_empty());
    }

    #[test]
    fn gemini_runs_with_the_configuration_s_environment() {
        let mut config = GeminiConfig::new();
        config.env = crate::command::env([("GEMINI_API_KEY", "k")]);
        assert_eq!(config.wrap_config().env, config.env);
    }
}
