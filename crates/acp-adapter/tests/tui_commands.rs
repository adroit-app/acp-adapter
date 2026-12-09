//! Native continuations preserve the session and its configured account.
use acp_adapter::acp::v1::schema::{SessionConfigOption, SessionConfigSelectOption, SessionId};
use acp_adapter::adapter::Backend;
use acp_adapter::claude::{ClaudeBackend, ClaudeConfig};
use acp_adapter::codex::{CodexBackend, CodexConfig};

fn choice(id: &'static str, value: &'static str) -> SessionConfigOption {
    SessionConfigOption::select(
        id,
        id,
        value,
        vec![SessionConfigSelectOption::new(value, value)],
    )
}

#[test]
fn claude_resumes_the_current_choices_without_print_or_permission_helper_arguments() {
    let root = std::env::temp_dir();
    let mut config = ClaudeConfig::new(vec!["private-helper".into()]);
    config.program = root.join("custom claude");
    config.args = vec!["--settings".into(), "profile with spaces.json".into()];
    config.config_dir = Some(root.join("work-account"));
    config.env = vec![("CLAUDE_CONFIG_DIR".into(), "superseded".into())];
    config.model = Some("old-model".into());
    let backend = ClaudeBackend::new(config.clone());
    assert!(backend.supports_tui());
    let terminal = backend
        .tui_command(
            &SessionId::new("native-id"),
            &root,
            &[
                choice("model", "current-model"),
                choice("thought_level", "high"),
                choice("mode", "plan"),
            ],
        )
        .unwrap();
    assert_eq!(terminal.command, config.program.to_str().unwrap());
    assert_eq!(terminal.cwd.as_deref(), Some(root.as_path()));
    assert_eq!(terminal.session_id.0.as_ref(), "native-id");
    assert_eq!(
        terminal.args,
        [
            "--settings",
            "profile with spaces.json",
            "--resume",
            "native-id",
            "--model",
            "current-model",
            "--effort",
            "high",
            "--permission-mode",
            "plan"
        ]
    );
    assert_eq!(terminal.env.last().unwrap().name, "CLAUDE_CONFIG_DIR");
    assert_eq!(
        terminal.env.last().unwrap().value,
        root.join("work-account").to_str().unwrap()
    );
}

#[test]
fn codex_resumes_the_native_thread_with_current_model_and_effort_as_distinct_arguments() {
    let root = std::env::temp_dir();
    let mut config = CodexConfig::new();
    config.program = root.join("custom codex");
    config.args = vec!["--profile".into(), "work profile".into()];
    config.home = Some(root.join("codex-account"));
    config.model = Some("old-model".into());
    let backend = CodexBackend::new(config.clone());
    let terminal = backend
        .tui_command(
            &SessionId::new("--native-id"),
            &root,
            &[
                choice("model", "current-model"),
                choice("thought_level", "xhigh"),
            ],
        )
        .unwrap();
    assert_eq!(terminal.command, config.program.to_str().unwrap());
    assert_eq!(
        terminal.args,
        [
            "--profile",
            "work profile",
            "resume",
            "--model",
            "current-model",
            "-c",
            "model_reasoning_effort=\"xhigh\"",
            "--",
            "--native-id"
        ]
    );
    assert_eq!(terminal.env.last().unwrap().name, "CODEX_HOME");
    assert_eq!(
        terminal.env.last().unwrap().value,
        root.join("codex-account").to_str().unwrap()
    );
}

#[test]
fn relative_account_directories_and_working_directories_are_refused() {
    let root = std::env::temp_dir();
    let mut config = CodexConfig::new();
    config.home = Some("relative-account".into());
    assert!(
        CodexBackend::new(config)
            .tui_command(&SessionId::new("s"), &root, &[])
            .is_err()
    );
    let backend = CodexBackend::new(CodexConfig::new());
    assert!(
        backend
            .tui_command(&SessionId::new("s"), std::path::Path::new("relative"), &[])
            .is_err()
    );
}

#[test]
fn claude_default_permission_mode_overrides_a_more_permissive_launch_profile() {
    let mut config = ClaudeConfig::new(Vec::new());
    config.args = vec!["--permission-mode".into(), "acceptEdits".into()];
    let terminal = ClaudeBackend::new(config)
        .tui_command(
            &SessionId::new("native"),
            &std::env::temp_dir(),
            &[choice("mode", "default")],
        )
        .unwrap();
    assert_eq!(
        &terminal.args[terminal.args.len() - 2..],
        ["--permission-mode", "default"]
    );
}

#[cfg(unix)]
#[test]
fn unrepresentable_arguments_are_refused_instead_of_silently_changed() {
    use std::os::unix::ffi::OsStringExt;
    let mut config = ClaudeConfig::new(Vec::new());
    config.args.push(std::ffi::OsString::from_vec(vec![0xff]));
    assert!(
        ClaudeBackend::new(config)
            .tui_command(&SessionId::new("s"), &std::env::temp_dir(), &[])
            .is_err()
    );
}
