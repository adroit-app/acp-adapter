//! Read native sign-in state without allocating a conversation or exposing accounts.
#![cfg(unix)]

use acp_adapter::{ClaudeConfig, CodexConfig, auth::SignIn};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn fixture(provider: &str, name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(provider)
        .join(name)
}

fn executable(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test]
async fn claude_status_uses_the_same_global_settings_arguments_as_its_session() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("configured-auth");
    executable(
        &program,
        "#!/usr/bin/env perl\nuse JSON::PP; my $selected=@ARGV>1 && $ARGV[0] eq '--settings' && $ARGV[1] eq $ENV{AUTH_SETTINGS}; print encode_json({loggedIn=>$selected?JSON::PP::false:JSON::PP::true,apiProvider=>'firstParty'}),qq(\\n);\n",
    );
    let settings = dir.path().join("settings.json");
    let mut config = ClaudeConfig::new(vec![]);
    config.program = program;
    config.args = vec!["--settings".into(), settings.clone().into()];
    config.env = vec![("AUTH_SETTINGS".into(), settings.into())];
    assert_eq!(config.auth_status().await, SignIn::SignedOut);
}

#[tokio::test]
async fn codex_status_never_records_native_credential_diagnostics() {
    use std::sync::{Arc, Mutex};
    struct Capture(Arc<Mutex<Vec<String>>>);
    impl tracing::Subscriber for Capture {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Visitor<'a>(&'a mut Vec<String>);
            impl tracing::field::Visit for Visitor<'_> {
                fn record_debug(&mut self, _: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                    self.0.push(format!("{value:?}"));
                }
            }
            event.record(&mut Visitor(&mut self.0.lock().unwrap()));
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("credential-diagnostic");
    executable(
        &program,
        "#!/usr/bin/env perl\nprint STDERR qq(SYNTHETIC_NATIVE_CREDENTIAL_DIAGNOSTIC\\n); exec {$ENV{AUTH_FIXTURE}} $ENV{AUTH_FIXTURE},@ARGV or die $!;\n",
    );
    let messages = Arc::new(Mutex::new(Vec::new()));
    let _guard = tracing::subscriber::set_default(Capture(messages.clone()));
    let mut config = CodexConfig::new();
    config.program = program;
    config.home = Some(dir.path().to_path_buf());
    config.env = vec![("AUTH_FIXTURE".into(), fixture("codex", "fake-codex").into())];
    assert_eq!(config.auth_status().await, SignIn::SignedIn);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        !messages
            .lock()
            .unwrap()
            .join("\n")
            .contains("SYNTHETIC_NATIVE_CREDENTIAL_DIAGNOSTIC")
    );
}

#[tokio::test]
async fn claude_checks_the_selected_home_and_keeps_unavailable_distinct_from_signed_out() {
    let dir = tempfile::tempdir().unwrap();
    let selected = dir.path().join("selected account");
    std::fs::create_dir(&selected).unwrap();
    let log = dir.path().join("environment.log");
    let mut config = ClaudeConfig::new(vec![]);
    config.program = fixture("claude", "fake-claude");
    config.config_dir = Some(selected.clone());
    config.env = vec![
        (
            "CLAUDE_CONFIG_DIR".into(),
            dir.path().join("ambient").into(),
        ),
        ("FAKE_ENV_LOG".into(), log.clone().into()),
        ("FAKE_ENV_NAMES".into(), "CLAUDE_CONFIG_DIR".into()),
    ];
    assert_eq!(config.auth_status().await, SignIn::SignedIn);
    let checked = std::fs::read_to_string(log).unwrap();
    assert!(checked.contains("auth status --json"), "{checked}");
    assert!(
        checked.contains(&format!("CLAUDE_CONFIG_DIR={}", selected.display())),
        "{checked}"
    );
    assert!(!checked.contains("--session-id"));
    config.program = fixture("claude", "fake-claude-signed-out");
    assert_eq!(config.auth_status().await, SignIn::SignedOut);
    config.program = dir.path().join("missing-program");
    assert_eq!(config.auth_status().await, SignIn::Unknown);
}

#[tokio::test]
async fn codex_reads_the_selected_account_without_a_thread_or_usage_query() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("signed-out account");
    let ready = dir.path().join("configured account");
    std::fs::create_dir(&missing).unwrap();
    std::fs::create_dir(&ready).unwrap();
    std::fs::write(missing.join("signed-out"), "").unwrap();
    let log = dir.path().join("native.log");
    let mut config = CodexConfig::new();
    config.program = fixture("codex", "fake-codex");
    config.args = vec!["--log".into(), log.clone().into()];
    config.env = vec![("CODEX_HOME".into(), ready.clone().into())];
    config.home = Some(missing.clone());
    assert_eq!(config.auth_status().await, SignIn::SignedOut);
    config.home = Some(ready.clone());
    assert_eq!(config.auth_status().await, SignIn::SignedIn);
    std::fs::write(ready.join("api-key"), "SYNTHETIC_NOT_A_CREDENTIAL").unwrap();
    assert_eq!(config.auth_status().await, SignIn::SignedIn);
    let checked = std::fs::read_to_string(log).unwrap();
    assert!(checked.contains("account/read"), "{checked}");
    for forbidden in [
        "thread/start",
        "thread/resume",
        "thread/fork",
        "account/rateLimits/read",
        "SYNTHETIC_NOT_A_CREDENTIAL",
    ] {
        assert!(!checked.contains(forbidden), "{checked}");
    }
    config.program = dir.path().join("missing-program");
    assert_eq!(config.auth_status().await, SignIn::Unknown);
}

#[tokio::test]
async fn cancelling_a_status_check_stops_the_native_program() {
    use std::os::unix::fs::PermissionsExt;
    for provider in ["claude", "codex"] {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("blocked-status");
        let pid_file = dir.path().join("pid");
        std::fs::write(&program,"#!/usr/bin/env perl\nopen my $out,'>',$ENV{STATUS_PID} or die $!; print $out $$; close $out; select undef,undef,undef,3600;\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let env = vec![("STATUS_PID".into(), pid_file.clone().into())];
        let task = if provider == "claude" {
            let mut config = ClaudeConfig::new(vec![]);
            config.program = program;
            config.env = env;
            tokio::spawn(async move { config.auth_status().await })
        } else {
            let mut config = CodexConfig::new();
            config.program = program;
            config.env = env;
            tokio::spawn(async move { config.auth_status().await })
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !pid_file.exists() && !task.is_finished() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        task.abort();
        let _ = task.await;
        let pid: i32 = std::fs::read_to_string(pid_file)
            .expect("the status probe must start its native program")
            .parse()
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        // The process is our disposable child, never a user's native agent.
        while unsafe { libc::kill(pid, 0) } == 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        if alive {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert!(!alive, "{provider} status child survived cancellation");
    }
}
