//! Antigravity CLI through its official ACP server and the shared adapter.

use std::ffi::OsString;

use crate::adapter::Adapter;
use crate::wrap::{self, WrapBackend, WrapConfig};

/// The Antigravity CLI executable, looked up on `PATH`.
pub const PROGRAM: &str = "agy";

/// Runs `agy acp`, followed by the given Antigravity arguments.
/// Set the returned configuration's program and environment to choose
/// another executable or account.
pub fn config<I, S>(args: I) -> WrapConfig
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    WrapConfig::new(
        PROGRAM,
        std::iter::once(OsString::from("acp")).chain(args.into_iter().map(Into::into)),
    )
}

/// The terminal sign-in for the same Antigravity invocation, preserving
/// its configured program, arguments and environment. Run it in a terminal.
pub fn login_command(config: &WrapConfig) -> std::process::Command {
    // A process command preserves OS-native account paths instead of
    // converting its arguments to the strings LoginCommand holds.
    let mut command = std::process::Command::new(&config.program);
    command.args(&config.args).arg("--login");
    for (name, value) in &config.env {
        command.env(name, value);
    }
    command
}

/// The ACP Agent for the Antigravity CLI the configuration runs.
pub async fn adapter(config: WrapConfig) -> Result<Adapter<WrapBackend>, crate::acp::Error> {
    wrap::adapter(config).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_login_keeps_the_configured_program_arguments_and_environment() {
        let mut config = config(["--gemini-dir", "/work/account", "--sandbox"]);
        config.program = "/opt/agy".into();
        config.env = crate::command::env([("ACCOUNT", "personal"), ("ACCOUNT", "work")]);
        let login = login_command(&config);
        assert_eq!(
            super::config(["--sandbox"]).program,
            std::path::Path::new(PROGRAM)
        );
        assert_eq!(login.get_program(), "/opt/agy");
        assert_eq!(
            login.get_args().collect::<Vec<_>>(),
            [
                "acp",
                "--gemini-dir",
                "/work/account",
                "--sandbox",
                "--login"
            ]
        );
        let output_env = login
            .get_envs()
            .map(|(key, value)| (key.to_owned(), value.unwrap().to_owned()))
            .collect::<Vec<_>>();
        assert_eq!(output_env, crate::command::env([("ACCOUNT", "work")]));
    }

    #[cfg(unix)]
    #[test]
    fn terminal_login_preserves_arguments_that_are_not_utf8() {
        use std::os::unix::ffi::OsStringExt;
        let argument = OsString::from_vec(vec![b'/', 0xff]);
        let configured = config([argument.clone()]);
        assert_eq!(
            login_command(&configured).get_args().nth(1),
            Some(argument.as_os_str())
        );
    }
}
