//! Claude's launch settings are resolved here, not in an ACP client.
use super::ClaudeConfig;
use crate::adapter::permissions::Profile;
use serde::Deserialize;
use serde_json::json;
use std::io::Read;
use std::path::Path;

fn invalid(message: &str) -> crate::acp::Error {
    crate::acp::Error::invalid_params().data(message)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Custom {
    agent: String,
    permission_mode: String,
    disallowed_tools: Vec<String>,
}

pub(crate) fn configure(
    config: ClaudeConfig,
    profile: &Profile,
    cwd: &Path,
) -> Result<ClaudeConfig, crate::acp::Error> {
    configure_with(config, profile, || protected(cwd))
}

pub(crate) fn validate(config: ClaudeConfig, profile: &Profile) -> Result<(), crate::acp::Error> {
    configure_with(config, profile, || Ok(Vec::new())).map(|_| ())
}

fn configure_with(
    mut config: ClaudeConfig,
    profile: &Profile,
    protected: impl FnOnce() -> Result<Vec<String>, crate::acp::Error>,
) -> Result<ClaudeConfig, crate::acp::Error> {
    if matches!(profile, Profile::Default) {
        return Ok(config);
    }
    if config
        .args
        .iter()
        .filter_map(|arg| arg.to_str())
        .any(|arg| {
            matches!(
                arg.split('=').next().unwrap_or(""),
                "--settings"
                    | "--allowedTools"
                    | "--allowed-tools"
                    | "--disallowedTools"
                    | "--disallowed-tools"
                    | "--permission-mode"
                    | "--dangerously-skip-permissions"
                    | "--allow-dangerously-skip-permissions"
            )
        })
    {
        return Err(invalid(
            "launch permission profiles cannot be combined with opaque Claude permission arguments",
        ));
    }
    let settings = match profile {
        Profile::Default => unreachable!(),
        Profile::ReadOnly => {
            if !cfg!(unix) {
                return Err(invalid(
                    "Claude read-only launches require a supported native sandbox platform",
                ));
            }
            let protected = protected()?;
            json!({"permissions":{"deny":["Edit","Write","NotebookEdit"]},"sandbox":{"enabled":true,"failIfUnavailable":true,"allowUnsandboxedCommands":false,"autoAllowBashIfSandboxed":false,"filesystem":{"denyWrite":protected}}})
        }
        Profile::Custom(value) => {
            let custom: Custom = serde_json::from_value(value.clone())
                .map_err(|_| invalid("invalid Claude launch permissions"))?;
            if custom.agent != "claude" {
                return Err(invalid(
                    "the custom permission profile does not match Claude Code",
                ));
            }
            if !matches!(
                custom.permission_mode.as_str(),
                "" | "default" | "acceptEdits" | "plan" | "dontAsk" | "auto" | "bypassPermissions"
            ) || custom
                .disallowed_tools
                .iter()
                .any(|tool| tool.trim().is_empty())
            {
                return Err(invalid("invalid Claude launch permissions"));
            }
            if !custom.permission_mode.is_empty() {
                config.permission_mode = Some(custom.permission_mode);
            }
            json!({"permissions":{"deny":custom.disallowed_tools}})
        }
    };
    config
        .args
        .extend(["--settings".into(), settings.to_string().into()]);
    Ok(config)
}

fn protected(cwd: &Path) -> Result<Vec<String>, crate::acp::Error> {
    if !cwd.is_absolute() {
        return Err(invalid("read-only launches require an absolute directory"));
    }
    let cwd = cwd
        .canonicalize()
        .map_err(|_| invalid("the read-only working directory cannot be resolved"))?;
    if !cwd.is_dir() {
        return Err(invalid(
            "the read-only working directory is not a directory",
        ));
    }
    let mut paths = vec![cwd.clone()];
    // Claude allows a linked checkout's shared git directory for commits.
    // That directory needs an explicit denial when it lies outside the workspace.
    for ancestor in cwd.ancestors() {
        let dot_git = ancestor.join(".git");
        let git = if dot_git.is_dir() {
            Some(dot_git)
        } else if dot_git.is_file() {
            let pointer = bounded(&dot_git)?;
            let relative = pointer
                .trim()
                .strip_prefix("gitdir:")
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .ok_or_else(|| invalid("the read-only git directory cannot be resolved"))?;
            let git = ancestor.join(relative);
            let common = git.join("commondir");
            if common.exists() {
                Some(git.join(bounded(&common)?.trim()))
            } else {
                Some(git)
            }
        } else {
            None
        };
        if let Some(git) = git {
            let git = git
                .canonicalize()
                .map_err(|_| invalid("the read-only git directory cannot be resolved"))?;
            if !git.starts_with(&cwd) {
                paths.push(git);
            }
            break;
        }
    }
    paths
        .into_iter()
        .map(|path| {
            path.into_os_string()
                .into_string()
                .map_err(|_| invalid("read-only paths must be Unicode"))
        })
        .collect()
}

fn bounded(path: &Path) -> Result<String, crate::acp::Error> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A file replaced by a FIFO must not block the worker while opening.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|_| invalid("the read-only git metadata cannot be read"))?;
    let metadata = file
        .metadata()
        .map_err(|_| invalid("the read-only git metadata cannot be read"))?;
    if !metadata.is_file() {
        return Err(invalid("the read-only git metadata is not a regular file"));
    }
    if metadata.len() > 65536 {
        return Err(invalid("the read-only git metadata is too large"));
    }
    let mut text = String::new();
    file.take(65537)
        .read_to_string(&mut text)
        .map_err(|_| invalid("the read-only git metadata cannot be read"))?;
    if text.len() > 65536 {
        return Err(invalid("the read-only git metadata is too large"));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use serde_json::Value;
    use serde_json::json;

    #[cfg(unix)]
    #[test]
    fn git_metadata_must_be_a_bounded_regular_file() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("commondir");
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // The owned path and C string remain valid for this synchronous call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(bounded(&path).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, vec![b'a'; 65537]).unwrap();
        assert!(bounded(&path).is_err());
        std::fs::write(&path, "../..\n").unwrap();
        assert_eq!(bounded(&path).unwrap(), "../..\n");
    }

    #[test]
    fn an_empty_custom_mode_keeps_the_configured_native_choice() {
        let mut config = ClaudeConfig::new(vec![]);
        config.permission_mode = Some("plan".into());
        let profile =
            Profile::Custom(json!({"agent":"claude","permission_mode":"","disallowed_tools":[]}));
        assert_eq!(
            configure(config, &profile, Path::new("/unused"))
                .unwrap()
                .permission_mode
                .as_deref(),
            Some("plan")
        );
    }

    #[test]
    fn a_linked_worktree_protects_its_shared_git_directory_too() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("linked");
        let common = dir.path().join("repository/.git");
        let git = common.join("worktrees/linked");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&git).unwrap();
        std::fs::write(cwd.join(".git"), format!("gitdir: {}\n", git.display())).unwrap();
        std::fs::write(git.join("commondir"), "../..\n").unwrap();
        assert_eq!(
            protected(&cwd).unwrap(),
            vec![
                cwd.canonicalize().unwrap().to_str().unwrap(),
                common.canonicalize().unwrap().to_str().unwrap()
            ]
        );
        std::fs::write(cwd.join(".git"), "not a git pointer").unwrap();
        assert!(protected(&cwd).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn read_only_restricts_both_editing_tools_and_the_shell_without_auto_approvals() {
        let dir = tempfile::tempdir().unwrap();
        let mut base = ClaudeConfig::new(vec!["helper".into()]);
        base.model = Some("sonnet".into());
        base.env = crate::command::env([("ACCOUNT", "private-account")]);
        let selected = configure(base.clone(), &Profile::ReadOnly, dir.path()).unwrap();
        assert_eq!(selected.model, base.model);
        assert_eq!(selected.env, base.env);
        let index = selected
            .args
            .iter()
            .position(|arg| arg == "--settings")
            .unwrap();
        let settings: Value =
            serde_json::from_str(selected.args[index + 1].to_str().unwrap()).unwrap();
        assert_eq!(settings["sandbox"]["enabled"], true);
        assert_eq!(settings["sandbox"]["failIfUnavailable"], true);
        assert_eq!(settings["sandbox"]["allowUnsandboxedCommands"], false);
        assert_eq!(settings["sandbox"]["autoAllowBashIfSandboxed"], false);
        assert_eq!(
            settings["sandbox"]["filesystem"]["denyWrite"],
            json!([dir.path().canonicalize().unwrap()])
        );
        assert_eq!(
            settings["permissions"]["deny"],
            json!(["Edit", "Write", "NotebookEdit"])
        );
    }

    #[test]
    fn a_foreign_custom_profile_or_conflicting_opaque_settings_are_refused() {
        let mut config = ClaudeConfig::new(vec!["helper".into()]);
        config.args = vec!["--settings".into(), "private-settings.json".into()];
        assert!(configure(config.clone(), &Profile::Default, Path::new("/not-opened")).is_ok());
        assert!(configure(config, &Profile::ReadOnly, Path::new("/not-opened")).is_err());
        let foreign = Profile::Custom(
            json!({"agent":"codex","sandbox_mode":"read-only","approval_policy":"on-request"}),
        );
        assert!(
            configure(
                ClaudeConfig::new(vec![]),
                &foreign,
                Path::new("/not-opened")
            )
            .is_err()
        );
    }
}
