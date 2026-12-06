//! Whether Goose can work, and how it is set up. Pure: the backend feeds
//! the errors Goose answers with here.
//!
//! Goose has no account to sign in to: it works once a provider is
//! configured (`goose configure`), and refuses to open a session until one
//! is. The refusal's shape was recorded from Goose 1.60 with no
//! configuration.

use std::path::{Path, PathBuf};

use crate::acp::v1::schema::AuthMethodTerminal;

/// What a client is told when Goose has no provider configured.
pub const UNCONFIGURED: &str =
    "Goose has no provider configured; run `goose configure` to choose one and sign in to it";

/// Whether an error Goose answered with says it has no provider
/// configured. Goose answers that as an internal error naming its
/// `GOOSE_PROVIDER` setting.
pub fn unconfigured(error: &crate::acp::Error) -> bool {
    let names_the_setting = error.message.contains("GOOSE_PROVIDER")
        || error
            .data
            .as_ref()
            .is_some_and(|data| data.to_string().contains("GOOSE_PROVIDER"));
    error.code == crate::acp::Error::internal_error().code && names_the_setting
}

/// The error a client is given in place of Goose's own: `auth_required`
/// for a Goose with no provider configured, so the client offers the
/// login methods; the error as Goose gave it otherwise.
pub fn refusal(error: crate::acp::Error) -> crate::acp::Error {
    if unconfigured(&error) {
        crate::acp::Error::auth_required().data(UNCONFIGURED)
    } else {
        error
    }
}

/// The terminal method that sets Goose up, for a client to run with its
/// `args` appended to the command it starts the adapter with: `prefix`,
/// then the flag [`login_command`] reads.
pub fn login_methods(prefix: &[String]) -> Vec<AuthMethodTerminal> {
    let args = prefix
        .iter()
        .cloned()
        .chain(["--login".to_string()])
        .collect::<Vec<_>>();
    vec![
        AuthMethodTerminal::new("goose-configure", "Goose provider")
            .description(
                "Choose Goose's provider and sign in to it with `goose configure`".to_string(),
            )
            .args(args),
    ]
}

/// The command that sets Goose up, interactively: `goose configure`.
pub fn login_command(program: &Path) -> (PathBuf, Vec<String>) {
    (program.to_path_buf(), vec!["configure".to_string()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Goose 1.60's answer to `session/new` with no provider configured.
    fn no_provider() -> crate::acp::Error {
        serde_json::from_value(json!({
            "code": -32603,
            "message": "Internal error",
            "data": "Failed to resolve provider and model: Configuration value not found: GOOSE_PROVIDER",
        }))
        .unwrap()
    }

    #[test]
    fn an_internal_error_naming_the_provider_setting_is_unconfigured() {
        assert!(unconfigured(&no_provider()));
        let in_message: crate::acp::Error = serde_json::from_value(json!({
            "code": -32603, "message": "Configuration value not found: GOOSE_PROVIDER",
        }))
        .unwrap();
        assert!(unconfigured(&in_message));
    }

    #[test]
    fn other_errors_are_not_unconfigured() {
        assert!(!unconfigured(
            &crate::acp::Error::internal_error().data("database is locked")
        ));
        assert!(!unconfigured(
            &crate::acp::Error::invalid_params().data("GOOSE_PROVIDER")
        ));
    }

    #[test]
    fn an_unconfigured_goose_is_refused_as_needing_a_sign_in_and_says_how() {
        let refused = refusal(no_provider());
        assert_eq!(refused.code, crate::acp::Error::auth_required().code);
        assert_eq!(refused.data, Some(json!(UNCONFIGURED)));
    }

    #[test]
    fn other_refusals_stay_goose_s_own() {
        let error = crate::acp::Error::internal_error().data("database is locked");
        assert_eq!(refusal(error.clone()), error);
    }

    #[test]
    fn the_login_reruns_the_adapter_with_the_login_flag_and_runs_goose_configure() {
        let methods = login_methods(&["goose".to_string()]);
        assert_eq!(methods.len(), 1);
        assert_eq!(methods[0].args, ["goose", "--login"]);
        assert_eq!(login_command(Path::new("goose")).1, ["configure"]);
    }
}
