//! Native launch policy belongs to Codex, including resumed threads.
use super::CodexConfig;
use crate::adapter::permissions::Profile;
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Default)]
pub(super) struct Policy {
    sandbox: Option<String>,
    approval: Option<String>,
}

impl Policy {
    pub(super) fn apply(&self, params: &mut Value) {
        if let Some(value) = &self.sandbox {
            params["sandbox"] = value.clone().into();
        }
        if let Some(value) = &self.approval {
            params["approvalPolicy"] = value.clone().into();
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Custom {
    agent: String,
    sandbox_mode: String,
    approval_policy: String,
}

fn invalid() -> crate::acp::Error {
    crate::acp::Error::invalid_params().data("invalid or conflicting Codex launch permissions")
}

pub(super) fn configure(
    mut config: CodexConfig,
    profile: &Profile,
) -> Result<(CodexConfig, Policy), crate::acp::Error> {
    if matches!(profile, Profile::Default) {
        return Ok((config, Policy::default()));
    }
    if config
        .args
        .iter()
        .filter_map(|arg| arg.to_str())
        .any(|arg| {
            matches!(
                arg.split('=').next().unwrap_or(""),
                "--yolo"
                    | "--dangerously-bypass-approvals-and-sandbox"
                    | "--full-auto"
                    | "--sandbox"
                    | "-s"
                    | "--ask-for-approval"
                    | "-a"
            )
        })
    {
        return Err(invalid());
    }
    let policy = match profile {
        Profile::Default => unreachable!(),
        Profile::ReadOnly => Policy {
            sandbox: Some("read-only".into()),
            approval: None,
        },
        Profile::Custom(value) => {
            let custom: Custom = serde_json::from_value(value.clone()).map_err(|_| invalid())?;
            if custom.agent != "codex"
                || !matches!(
                    custom.sandbox_mode.as_str(),
                    "" | "read-only" | "workspace-write" | "danger-full-access"
                )
                || !matches!(
                    custom.approval_policy.as_str(),
                    "" | "untrusted" | "on-failure" | "on-request" | "never"
                )
            {
                return Err(invalid());
            }
            Policy {
                sandbox: (!custom.sandbox_mode.is_empty()).then_some(custom.sandbox_mode),
                approval: (!custom.approval_policy.is_empty()).then_some(custom.approval_policy),
            }
        }
    };
    for (key, value) in [
        ("sandbox_mode", &policy.sandbox),
        ("approval_policy", &policy.approval),
    ] {
        if let Some(value) = value {
            config.args.extend([
                "-c".into(),
                format!("{key}={}", serde_json::json!(value)).into(),
            ]);
        }
    }
    Ok((config, policy))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn read_only_applies_to_native_thread_requests_and_the_resumed_tui() {
        let base = CodexConfig {
            env: crate::command::env([("ACCOUNT", "private-account")]),
            ..Default::default()
        };
        let (config, policy) = configure(base.clone(), &Profile::ReadOnly).unwrap();
        assert_eq!(config.env, base.env);
        let mut params = json!({"threadId":"retained","cwd":"/workspace"});
        policy.apply(&mut params);
        assert_eq!(params["sandbox"], "read-only");
        assert!(params.get("approvalPolicy").is_none());
        assert!(
            config
                .args
                .windows(2)
                .any(|pair| pair[0] == "-c" && pair[1] == "sandbox_mode=\"read-only\"")
        );
    }

    #[test]
    fn custom_native_policies_are_validated_without_mutating_the_default() {
        let custom = Profile::Custom(
            json!({"agent":"codex","sandbox_mode":"workspace-write","approval_policy":"on-request"}),
        );
        let (_, policy) = configure(CodexConfig::default(), &custom).unwrap();
        let mut params = json!({});
        policy.apply(&mut params);
        assert_eq!(
            params,
            json!({"sandbox":"workspace-write","approvalPolicy":"on-request"})
        );
        let foreign = Profile::Custom(
            json!({"agent":"claude","permission_mode":"plan","disallowed_tools":[]}),
        );
        assert!(configure(CodexConfig::default(), &foreign).is_err());
        let config = CodexConfig {
            args: vec!["--yolo".into()],
            ..Default::default()
        };
        assert!(configure(config.clone(), &Profile::Default).is_ok());
        assert!(configure(config, &Profile::ReadOnly).is_err());
    }
}
