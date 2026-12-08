//! Checkpoint namespaces follow the same account-directory overrides as launches.
use acp_adapter::adapter::Backend;
use acp_adapter::claude::{ClaudeBackend, ClaudeConfig};
use acp_adapter::codex::{CodexBackend, CodexConfig};

#[test]
fn claude_checkpoints_follow_the_explicit_directory_before_environment_overrides() {
    let root = std::env::temp_dir();
    let mut config = ClaudeConfig::new(Vec::new());
    config.env = vec![(
        "CLAUDE_CONFIG_DIR".into(),
        root.join("environment-account").into(),
    )];
    config.config_dir = Some(root.join("explicit-account"));
    let explicit = ClaudeBackend::new(config.clone())
        .checkpoint_scope()
        .expect("a known account directory");
    config.env[0].1 = root.join("another-environment-account").into();
    assert_eq!(
        ClaudeBackend::new(config.clone())
            .checkpoint_scope()
            .as_ref(),
        Some(&explicit)
    );
    config.config_dir = None;
    assert_ne!(
        ClaudeBackend::new(config).checkpoint_scope().as_ref(),
        Some(&explicit)
    );
}

#[test]
fn codex_checkpoints_follow_the_explicit_home_before_environment_overrides() {
    let root = std::env::temp_dir();
    let mut config = CodexConfig::new();
    config.env = vec![("CODEX_HOME".into(), root.join("environment-account").into())];
    config.home = Some(root.join("explicit-account"));
    let explicit = CodexBackend::new(config.clone())
        .checkpoint_scope()
        .expect("a known account directory");
    config.env[0].1 = root.join("another-environment-account").into();
    assert_eq!(
        CodexBackend::new(config.clone())
            .checkpoint_scope()
            .as_ref(),
        Some(&explicit)
    );
    config.home = None;
    assert_ne!(
        CodexBackend::new(config).checkpoint_scope().as_ref(),
        Some(&explicit)
    );
}

#[test]
fn agent_namespaces_differ_even_when_their_account_directories_match() {
    let account = std::env::temp_dir().join("same-account");
    let mut claude = ClaudeConfig::new(Vec::new());
    claude.config_dir = Some(account.clone());
    let mut codex = CodexConfig::new();
    codex.home = Some(account);
    assert_ne!(
        ClaudeBackend::new(claude).checkpoint_scope(),
        CodexBackend::new(codex).checkpoint_scope()
    );
}

#[test]
fn the_same_account_directory_is_stable_across_equivalent_override_sources() {
    let home = std::env::temp_dir().join("checkpoint-home");
    let home_var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let mut claude = ClaudeConfig::new(Vec::new());
    claude.env = vec![
        (home_var.into(), home.clone().into()),
        ("CLAUDE_CONFIG_DIR".into(), home.join(".claude").into()),
    ];
    let environment = ClaudeBackend::new(claude.clone())
        .checkpoint_scope()
        .unwrap();
    claude.config_dir = Some(home.join(".claude"));
    assert_eq!(
        ClaudeBackend::new(claude).checkpoint_scope(),
        Some(environment)
    );
    let mut codex = CodexConfig::new();
    codex.env = vec![
        (home_var.into(), home.clone().into()),
        ("CODEX_HOME".into(), home.join(".codex").into()),
    ];
    let environment = CodexBackend::new(codex.clone()).checkpoint_scope().unwrap();
    codex.home = Some(home.join(".codex"));
    assert_eq!(
        CodexBackend::new(codex).checkpoint_scope(),
        Some(environment)
    );
}

#[test]
fn relative_account_directories_disable_checkpoints_instead_of_guessing_their_base() {
    let mut claude = ClaudeConfig::new(Vec::new());
    claude.config_dir = Some("accounts/work".into());
    let mut codex = CodexConfig::new();
    codex.home = Some("accounts/work".into());
    assert!(ClaudeBackend::new(claude).checkpoint_scope().is_none());
    assert!(CodexBackend::new(codex).checkpoint_scope().is_none());
}
