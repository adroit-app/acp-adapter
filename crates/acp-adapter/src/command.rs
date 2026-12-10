//! How acp-adapter runs an agent's programs: the environment a
//! configuration sets on each of them, and the command that signs the agent
//! in.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Environment variables set over the environment acp-adapter inherits, in
/// order: a later pair wins over an earlier one of the same name.
pub type Env = Vec<(OsString, OsString)>;

/// The value of `name` for a program run with `env`: the last pair in `env`
/// that sets it, or else the value acp-adapter inherited.
pub fn var(env: &[(OsString, OsString)], name: &str) -> Option<OsString> {
    env.iter()
        .rev()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var_os(name))
}

/// The home directory of a program run with `env`: the one `env` names, so
/// that an agent given a home of its own keeps its files there, or else
/// acp-adapter's own.
pub fn home(env: &[(OsString, OsString)]) -> Option<PathBuf> {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env.iter()
        .rev()
        .find(|(key, _)| key == name)
        .map(|(_, value)| PathBuf::from(value))
        .or_else(std::env::home_dir)
}

/// `env` with `name` set to `dir` after it, so that it wins, when `dir` is
/// given: a configuration's own field over the same variable in its
/// environment.
pub(crate) fn with_dir(env: &[(OsString, OsString)], name: &str, dir: Option<&Path>) -> Env {
    let mut env = env.to_vec();
    if let Some(dir) = dir {
        env.push((name.into(), dir.as_os_str().to_owned()));
    }
    env
}

/// Sets `env` on `command`, in order.
pub(crate) fn set(command: &mut tokio::process::Command, env: &[(OsString, OsString)]) {
    for (key, value) in env {
        command.env(key, value);
    }
}

/// Relative account paths resolve in the session's directory, so a
/// backend-wide namespace cannot safely identify them.
pub(crate) fn checkpoint_scope(agent: &str, directory: PathBuf) -> Option<String> {
    if !directory.is_absolute() {
        return None;
    }
    serde_json::to_string(&(agent, directory)).ok()
}

/// An ACP command must round-trip exactly; lossy paths could select a different
/// executable or account. Do not shell-join arguments.
pub(crate) fn terminal(
    session: &crate::acp::v1::schema::SessionId,
    program: &Path,
    args: Vec<OsString>,
    env: Env,
    cwd: &Path,
) -> Result<crate::acp::v1::schema::CreateTerminalRequest, crate::acp::Error> {
    use crate::acp::v1::schema::{CreateTerminalRequest, EnvVariable};
    fn text(value: &OsStr) -> Result<String, crate::acp::Error> {
        value
            .to_str()
            .filter(|value| !value.contains('\0'))
            .map(str::to_owned)
            .ok_or_else(|| {
                crate::acp::Error::invalid_params()
                    .data("the terminal command cannot be represented as ACP strings")
            })
    }
    if !cwd.is_absolute() {
        return Err(crate::acp::Error::invalid_params()
            .data("the terminal working directory must be absolute"));
    }
    text(cwd.as_os_str())?;
    Ok(
        CreateTerminalRequest::new(session.clone(), text(program.as_os_str())?)
            .args(args.iter().map(|arg| text(arg)).collect::<Result<_, _>>()?)
            .env(
                env.iter()
                    .map(|(name, value)| Ok(EnvVariable::new(text(name)?, text(value)?)))
                    .collect::<Result<_, crate::acp::Error>>()?,
            )
            .cwd(cwd.to_path_buf()),
    )
}

pub(crate) fn selected<'a>(
    options: &'a [crate::acp::v1::schema::SessionConfigOption],
    id: &str,
) -> Option<&'a str> {
    use crate::acp::v1::schema::SessionConfigKind;
    options
        .iter()
        .find(|option| option.id.0.as_ref() == id)
        .and_then(|option| match &option.kind {
            SessionConfigKind::Select(select) => Some(select.current_value.0.as_ref()),
            _ => None,
        })
}

/// A command that signs an agent in, run in a terminal.
#[derive(Clone, Debug, PartialEq)]
pub struct LoginCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Set on top of the environment of the program that runs it, in order,
    /// as [`Env`] is.
    pub env: Env,
}

pub(crate) fn configured_login(
    mut command: LoginCommand,
    args: &[OsString],
) -> Result<LoginCommand, crate::acp::Error> {
    let mut configured = args
        .iter()
        .map(|arg| {
            arg.to_str()
                .filter(|arg| !arg.contains('\0'))
                .map(str::to_owned)
                .ok_or_else(|| {
                    crate::acp::Error::invalid_params()
                        .data("native login arguments must be UTF-8 without NUL")
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    configured.extend(command.args);
    command.args = configured;
    Ok(command)
}

impl LoginCommand {
    /// The command to run, its environment set.
    pub fn command(&self) -> std::process::Command {
        let mut command = std::process::Command::new(&self.program);
        command.args(&self.args);
        for (key, value) in &self.env {
            command.env(key, value);
        }
        command
    }
}

/// Pairs of strings as an [`Env`].
pub fn env<I, K, V>(pairs: I) -> Env
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
{
    pairs
        .into_iter()
        .map(|(key, value)| (key.as_ref().to_owned(), value.as_ref().to_owned()))
        .collect()
}

/// A future workspace inherits its configuration from the directory above it.
#[cfg(feature = "session-options")]
pub(crate) async fn options_directory(
    cwd: &std::path::Path,
) -> Result<std::path::PathBuf, crate::acp::Error> {
    if !cwd.is_absolute() {
        return Err(
            crate::acp::Error::invalid_params().data("the options workspace must be absolute")
        );
    }
    for parent in cwd.ancestors() {
        match tokio::fs::metadata(parent).await {
            Ok(meta) if meta.is_dir() => return Ok(parent.to_path_buf()),
            Ok(_) => {
                return Err(crate::acp::Error::invalid_params()
                    .data("the options workspace is not a directory"));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(crate::acp::Error::internal_error().data(error.to_string())),
        }
    }
    Err(crate::acp::Error::invalid_params().data("the options workspace has no existing parent"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn configured_login_commands_keep_global_settings_and_the_basic_api_stays_compatible() {
        use crate::{ClaudeConfig, CodexConfig};
        let mut claude = ClaudeConfig::new(vec![]);
        claude.program = "/native/claude".into();
        claude.args = vec!["--settings".into(), "/accounts/Work/settings.json".into()];
        for (console, kind) in [(false, "--claudeai"), (true, "--console")] {
            let configured = claude.configured_login_command(console).unwrap();
            assert_eq!(configured.program, claude.program);
            assert_eq!(
                configured.args,
                [
                    "--settings",
                    "/accounts/Work/settings.json",
                    "auth",
                    "login",
                    kind
                ]
            );
            assert_eq!(claude.login_command(console).args, ["auth", "login", kind]);
        }
        let mut codex = CodexConfig::new();
        codex.program = "/native/codex".into();
        codex.args = vec!["-c".into(), "cli_auth_credentials_store=\"file\"".into()];
        assert_eq!(
            codex.configured_login_command(true).unwrap().args,
            [
                "-c",
                "cli_auth_credentials_store=\"file\"",
                "login",
                "--device-auth"
            ]
        );
        assert_eq!(
            codex.configured_login_command(false).unwrap().args,
            ["-c", "cli_auth_credentials_store=\"file\"", "login"]
        );
        assert_eq!(codex.login_command(false).args, ["login"]);
    }

    #[cfg(unix)]
    #[test]
    fn configured_login_commands_refuse_arguments_that_cannot_round_trip() {
        use std::os::unix::ffi::OsStringExt;
        for arg in [
            OsString::from_vec(vec![0xff]),
            OsString::from("bad\0argument"),
        ] {
            let mut claude = crate::ClaudeConfig::new(vec![]);
            claude.args = vec![arg.clone()];
            assert!(claude.configured_login_command(false).is_err());
            let mut codex = crate::CodexConfig::new();
            codex.args = vec![arg];
            assert!(codex.configured_login_command(false).is_err());
        }
    }
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn the_last_pair_of_a_name_wins() {
        let env = env([("ACP_ADAPTER_TEST_A", "1"), ("ACP_ADAPTER_TEST_A", "2")]);
        assert_eq!(var(&env, "ACP_ADAPTER_TEST_A"), Some("2".into()));
    }

    #[test]
    fn a_name_the_environment_does_not_set_is_the_inherited_one() {
        let path = std::env::var_os("PATH");
        assert!(path.is_some());
        assert_eq!(var(&env([("ACP_ADAPTER_TEST_B", "1")]), "PATH"), path);
        assert_eq!(var(&[], "ACP_ADAPTER_TEST_UNSET_ANYWHERE"), None);
    }

    #[test]
    fn a_name_the_environment_sets_wins_over_the_inherited_one() {
        let env = env([("PATH", "/only/here")]);
        assert_eq!(var(&env, "PATH"), Some("/only/here".into()));
    }

    #[test]
    fn the_home_of_a_program_is_the_one_its_environment_gives() {
        let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        assert_eq!(
            home(&env([(name, "/home/work")])),
            Some(PathBuf::from("/home/work"))
        );
        assert_eq!(home(&[]), std::env::home_dir());
    }

    #[test]
    fn a_configuration_s_own_directory_wins_over_the_same_variable_in_its_environment() {
        let env = env([("CODEX_HOME", "/from/env"), ("OTHER", "x")]);
        let merged = with_dir(&env, "CODEX_HOME", Some(Path::new("/from/field")));
        assert_eq!(var(&merged, "CODEX_HOME"), Some("/from/field".into()));
        assert_eq!(var(&merged, "OTHER"), Some("x".into()));
        assert_eq!(with_dir(&env, "CODEX_HOME", None), env);
    }

    #[cfg(unix)]
    #[test]
    fn a_value_that_is_not_utf8_is_kept_as_it_is() {
        use std::os::unix::ffi::OsStrExt;
        let value = OsStr::from_bytes(b"/home/\xff");
        let env = env([(OsStr::new("ACP_ADAPTER_TEST_C"), value)]);
        assert_eq!(var(&env, "ACP_ADAPTER_TEST_C").as_deref(), Some(value));
    }

    #[cfg(unix)]
    #[test]
    fn a_login_command_runs_its_program_with_its_arguments_and_environment() {
        let login = LoginCommand {
            program: "sh".into(),
            args: vec!["-c".into(), "printf %s \"$ACP_ADAPTER_TEST_D\"".into()],
            env: env([
                ("ACP_ADAPTER_TEST_D", "first"),
                ("ACP_ADAPTER_TEST_D", "set"),
            ]),
        };
        let output = login.command().output().unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout), "set");
    }
}
