//! Whether Claude Code is signed in, and whether a turn failed because it is
//! not. Pure: the process runs `claude auth status --json` and feeds what
//! Claude Code prints.
//!
//! The shapes matched here were not captured from a signed-out Claude Code
//! by this project. They come from the official Claude Code ACP adapter's
//! code and tests (`claude auth status --json` fields, the synthetic
//! "run /login" message, `authentication_failed`, HTTP 401). Where they come
//! from and how to capture the real ones is in
//! `docs/references/claude-code-sign-in.md`; when they differ, the tests
//! here are what to change first.

use std::path::{Path, PathBuf};

use crate::acp::v1::schema::AuthMethodTerminal;
use serde_json::Value;

/// What `claude auth status --json` says about the sign-in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignIn {
    /// Credentials are configured: a login, an API key, or a cloud provider
    /// whose credentials live outside Claude Code. Whether they still work
    /// shows only when a turn runs.
    SignedIn,
    /// No credentials: the user has to sign in.
    SignedOut,
    /// The status could not be read.
    Unknown,
}

/// Reads `claude auth status --json`'s output. A signed-out Claude Code exits
/// non-zero and still prints the status, so the exit status is not used.
pub fn sign_in(stdout: &str) -> SignIn {
    let Ok(status) = serde_json::from_str::<Value>(stdout.trim()) else {
        return SignIn::Unknown;
    };
    let named = |key: &str| {
        status[key]
            .as_str()
            .filter(|value| !value.is_empty() && *value != "none")
            .is_some()
    };
    let external = status["apiProvider"]
        .as_str()
        .is_some_and(|provider| provider != "firstParty");
    match status["loggedIn"].as_bool() {
        Some(true) => SignIn::SignedIn,
        _ if named("apiKeySource") || external => SignIn::SignedIn,
        Some(false) => SignIn::SignedOut,
        None => SignIn::Unknown,
    }
}

/// Whether `text` is Claude Code telling its terminal user to sign in.
fn asks_to_sign_in(text: &str) -> bool {
    let text = text.to_lowercase();
    let advice = text.contains("run /login")
        || text.contains("claude auth login")
        || text.contains("invalid api key")
        || text.contains("oauth token has expired")
        || text.contains("authentication_error")
        || text.contains("not logged in");
    // A usage-limit banner may mention /login to switch accounts; it is not
    // a missing sign-in.
    advice && !text.contains("limit")
}

fn text_of(message: &Value) -> Option<String> {
    let blocks = message["message"]["content"].as_array()?;
    let texts: Vec<&str> = blocks
        .iter()
        .filter_map(|block| block["text"].as_str())
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n"))
}

/// The assistant message Claude Code makes up when a turn cannot reach the
/// model for lack of a sign-in, with its text. Its text is advice for Claude
/// Code's own terminal and is not shown to the client.
pub fn sign_in_message(message: &Value) -> Option<String> {
    if message["type"] != "assistant" {
        return None;
    }
    let synthetic = message["message"]["model"] == "<synthetic>";
    let marked = message["error"] == "authentication_failed";
    let text = text_of(message)?;
    ((synthetic || marked) && (marked || asks_to_sign_in(&text))).then_some(text)
}

/// The reason a `result` message gives when its turn failed for lack of a
/// sign-in.
pub fn sign_in_result(message: &Value) -> Option<String> {
    if message["type"] != "result" || message["is_error"] != true {
        return None;
    }
    let text = message["result"]
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .or_else(|| {
            message["errors"]
                .as_array()
                .and_then(|errors| errors.first())
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    let unauthorized = message["api_error_status"].as_u64() == Some(401);
    (unauthorized || asks_to_sign_in(&text)).then(|| {
        if text.is_empty() {
            "Claude Code is not signed in".to_string()
        } else {
            text
        }
    })
}

/// The terminal methods that sign Claude Code in, for a client to run with
/// `args` appended to the command it starts the adapter with: `prefix`,
/// then the flags [`login_command`] reads.
pub fn login_methods(prefix: &[String]) -> Vec<AuthMethodTerminal> {
    let args = |extra: &[&str]| {
        prefix
            .iter()
            .cloned()
            .chain(extra.iter().map(|arg| arg.to_string()))
            .collect::<Vec<_>>()
    };
    vec![
        AuthMethodTerminal::new("claude-login", "Claude subscription")
            .description("Sign in to Claude Code with a Claude subscription".to_string())
            .args(args(&["--login"])),
        AuthMethodTerminal::new("console-login", "Anthropic Console")
            .description("Sign in to Claude Code with an Anthropic Console account".to_string())
            .args(args(&["--login", "--console"])),
    ]
}

/// The command that signs Claude Code in, interactively: `claude auth login`
/// for a Claude subscription or, with `console`, an Anthropic Console
/// account.
pub fn login_command(program: &Path, console: bool) -> (PathBuf, Vec<String>) {
    let kind = if console { "--console" } else { "--claudeai" };
    (
        program.to_path_buf(),
        vec!["auth".into(), "login".into(), kind.into()],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Assumed shapes: see the module documentation.

    #[test]
    fn a_login_is_signed_in() {
        let stdout = r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty","email":"a@example.com","subscriptionType":"max"}"#;
        assert_eq!(sign_in(stdout), SignIn::SignedIn);
    }

    #[test]
    fn no_login_and_no_key_is_signed_out() {
        assert_eq!(
            sign_in(r#"{"loggedIn":false,"authMethod":"none","apiProvider":"firstParty"}"#),
            SignIn::SignedOut
        );
    }

    #[test]
    fn an_api_key_or_a_cloud_provider_counts_as_signed_in_without_a_login() {
        assert_eq!(
            sign_in(r#"{"loggedIn":false,"apiKeySource":"ANTHROPIC_API_KEY"}"#),
            SignIn::SignedIn
        );
        assert_eq!(
            sign_in(r#"{"loggedIn":false,"apiProvider":"bedrock"}"#),
            SignIn::SignedIn
        );
    }

    #[test]
    fn a_status_that_cannot_be_read_is_unknown_not_signed_out() {
        assert_eq!(sign_in("Not JSON"), SignIn::Unknown);
        assert_eq!(sign_in(r#"{"email":"a@example.com"}"#), SignIn::Unknown);
    }

    #[test]
    fn the_made_up_message_telling_the_user_to_run_login_is_a_sign_in_failure() {
        for text in [
            "Not logged in · Please run /login",
            "Session expired. Please run /login to sign in again.",
            "Login expired · Run /login to sign in again, or re-authenticate your Anthropic profile",
        ] {
            let message = json!({ "type": "assistant", "parent_tool_use_id": null,
                "message": { "model": "<synthetic>", "role": "assistant",
                    "content": [{ "type": "text", "text": text }] } });
            assert_eq!(sign_in_message(&message).as_deref(), Some(text));
        }
    }

    #[test]
    fn an_assistant_message_marked_authentication_failed_is_a_sign_in_failure() {
        let message = json!({ "type": "assistant", "error": "authentication_failed",
            "message": { "model": "<synthetic>", "content": [{ "type": "text", "text": "Invalid API key" }] } });
        assert_eq!(
            sign_in_message(&message).as_deref(),
            Some("Invalid API key")
        );
    }

    #[test]
    fn the_model_mentioning_login_is_not_a_sign_in_failure() {
        let message = json!({ "type": "assistant", "message": { "model": "claude-opus-5-5",
            "content": [{ "type": "text", "text": "To fix it, run /login in the app." }] } });
        assert_eq!(sign_in_message(&message), None);
    }

    #[test]
    fn a_usage_limit_banner_is_not_a_sign_in_failure() {
        let message = json!({ "type": "assistant", "message": { "model": "<synthetic>",
            "content": [{ "type": "text", "text": "You've hit your usage limit · run /login to switch accounts" }] } });
        assert_eq!(sign_in_message(&message), None);
    }

    #[test]
    fn a_failed_result_that_says_to_log_in_or_was_unauthorized_is_a_sign_in_failure() {
        let advice = json!({ "type": "result", "subtype": "success", "is_error": true,
            "result": "Not logged in · Please run /login", "errors": [] });
        assert_eq!(
            sign_in_result(&advice).as_deref(),
            Some("Not logged in · Please run /login")
        );
        let unauthorized = json!({ "type": "result", "subtype": "error_during_execution",
            "is_error": true, "api_error_status": 401, "errors": ["API Error: 401"] });
        assert_eq!(
            sign_in_result(&unauthorized).as_deref(),
            Some("API Error: 401")
        );
    }

    #[test]
    fn other_failed_results_are_not_sign_in_failures() {
        let overloaded = json!({ "type": "result", "subtype": "error_during_execution",
            "is_error": true, "api_error_status": 529, "errors": ["API Error: overloaded"] });
        assert_eq!(sign_in_result(&overloaded), None);
        let success = json!({ "type": "result", "subtype": "success", "is_error": false,
            "result": "run /login" });
        assert_eq!(sign_in_result(&success), None);
    }

    #[test]
    fn the_logins_are_offered_as_flags_of_the_adapter_s_own_command() {
        let methods = login_methods(&[]);
        let args: Vec<&[String]> = methods.iter().map(|method| &method.args[..]).collect();
        assert_eq!(
            args,
            [
                &["--login".to_string()][..],
                &["--login".to_string(), "--console".to_string()][..]
            ]
        );
    }

    #[test]
    fn a_login_runs_claude_auth_login_for_the_account_kind() {
        let (program, args) = login_command(Path::new("claude"), false);
        assert_eq!(program, PathBuf::from("claude"));
        assert_eq!(args, ["auth", "login", "--claudeai"]);
        assert_eq!(login_command(Path::new("claude"), true).1[2], "--console");
    }
}
