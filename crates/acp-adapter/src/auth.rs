//! Whether an account is configured, without opening a conversation.

/// Whether the native provider has credentials or needs none. A successful
/// check does not establish that credentials will be accepted on a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignIn {
    /// Credentials are configured, or the selected provider needs none.
    SignedIn,
    /// The native provider says credentials are required and absent.
    SignedOut,
    /// The native program could not be asked or gave an unreadable answer.
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn status_values_have_no_account_contents_and_keep_the_legacy_type_path() {
        for (status, json) in [
            (SignIn::SignedIn, "\"signed_in\""),
            (SignIn::SignedOut, "\"signed_out\""),
            (SignIn::Unknown, "\"unknown\""),
        ] {
            let legacy: crate::claude::auth::SignIn = status;
            assert_eq!(serde_json::to_string(&legacy).unwrap(), json);
            assert_eq!(serde_json::from_str::<SignIn>(json).unwrap(), status);
        }
    }
}
