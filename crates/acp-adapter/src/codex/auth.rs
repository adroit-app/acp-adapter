//! Whether Codex is signed in, and how it signs in. Pure: the translation
//! asks the app server (`account/read`) and feeds its answer here.
//!
//! The shapes follow the app-server schema; a signed-out answer and an
//! unauthorized turn were not captured from a running Codex.

use std::path::{Path, PathBuf};

use crate::acp::v1::schema::AuthMethodTerminal;
use serde_json::Value;

/// Whether an `account/read` result says Codex has no account to work with:
/// none is signed in and Codex needs one, as it does with OpenAI as its
/// provider. A provider that needs no OpenAI account counts as signed in.
pub fn signed_out(result: &Value) -> bool {
    result["account"].is_null() && result["requiresOpenaiAuth"] == true
}

/// Whether a failed turn's error says the sign-in is missing or no longer
/// valid.
pub fn unauthorized(error: &Value) -> bool {
    error["codexErrorInfo"] == "unauthorized"
}

/// The terminal methods that sign Codex in, for a client to run with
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
        AuthMethodTerminal::new("codex-login", "ChatGPT account")
            .description("Sign in to Codex with a ChatGPT account in the browser".to_string())
            .args(args(&["--login"])),
        AuthMethodTerminal::new("codex-device-login", "ChatGPT account, by device code")
            .description(
                "Sign in to Codex with a ChatGPT account by entering a code on another device"
                    .to_string(),
            )
            .args(args(&["--login", "--device-auth"])),
    ]
}

/// The command that signs Codex in, interactively: `codex login`, by a
/// device code with `device`.
pub fn login_command(program: &Path, device: bool) -> (PathBuf, Vec<String>) {
    let mut args = vec!["login".to_string()];
    if device {
        args.push("--device-auth".into());
    }
    (program.to_path_buf(), args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn no_account_where_codex_needs_one_is_signed_out() {
        assert!(signed_out(
            &json!({ "account": null, "requiresOpenaiAuth": true })
        ));
    }

    #[test]
    fn an_account_or_a_provider_that_needs_none_is_signed_in() {
        assert!(!signed_out(&json!({
            "account": { "type": "chatgpt", "email": "a@example.com", "planType": "plus" },
            "requiresOpenaiAuth": true,
        })));
        assert!(!signed_out(
            &json!({ "account": { "type": "apiKey" }, "requiresOpenaiAuth": true })
        ));
        assert!(!signed_out(
            &json!({ "account": null, "requiresOpenaiAuth": false })
        ));
    }

    #[test]
    fn an_unauthorized_turn_needs_a_sign_in_and_others_do_not() {
        assert!(unauthorized(
            &json!({ "message": "401", "codexErrorInfo": "unauthorized" })
        ));
        assert!(!unauthorized(
            &json!({ "message": "busy", "codexErrorInfo": "serverOverloaded" })
        ));
    }

    #[test]
    fn the_logins_rerun_the_adapter_with_the_login_flags() {
        let methods = login_methods(&["codex".to_string()]);
        assert_eq!(methods[0].args, ["codex", "--login"]);
        assert_eq!(methods[1].args, ["codex", "--login", "--device-auth"]);
        assert_eq!(
            login_command(Path::new("codex"), true).1,
            ["login", "--device-auth"]
        );
        assert_eq!(login_command(Path::new("codex"), false).1, ["login"]);
    }
}
