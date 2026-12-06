//! How much of an account's usage limits is used, in one shape whatever the
//! agent.
//!
//! An account's limits are the plan's: how much of a window's allowance is
//! spent and when the window starts again, not what a session cost. They
//! belong to the account, so [`read`] reads them without a session; while a
//! session runs, the session tells them as the agent reports them, in
//! `_acp-adapter/usage-limits/changed`
//! ([`crate::adapter::ext::UsageLimitsChangedNotification`]).

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// How long an agent is given to say how much of its limits is used. The
/// agent asks its service over the network, so this is longer than a
/// command is given.
pub const READ_TIMEOUT: Duration = Duration::from_secs(15);

/// One account's usage limits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountUsage {
    /// The agent, by the name acp-adapter runs it under: `claude`, `codex`,
    /// …
    pub agent: String,
    /// Which of the agent's logins on this machine the limits are of: the
    /// directory the agent keeps it in. Absent when it is not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The account's limits, in the order the agent gives them; empty for
    /// an account the agent puts no limits on.
    pub limits: Vec<UsageLimit>,
}

/// One limit, and how much of it is used.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLimit {
    /// What to call the limit, such as `5h`, `Weekly` or `Weekly (Opus)`.
    pub label: String,
    /// What the limit counts usage over.
    pub window: Window,
    /// How much of the limit is used, from 0 to 100; above 100 once it is
    /// passed.
    pub percent: f64,
    /// The amount used and allowed, for a limit counted in a unit such as
    /// requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<Amount>,
    /// When the window starts again, in milliseconds since the epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<u64>,
    pub severity: Severity,
}

/// What a limit counts usage over.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Window {
    /// A span of this many minutes from when counting began.
    Rolling { minutes: u64 },
    /// A day, week or month of the calendar.
    Calendar { period: Period },
    /// A window the agent does not describe.
    Unknown,
}

/// A span of the calendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Period {
    Day,
    Week,
    Month,
}

/// An amount of a limit counted in a unit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Amount {
    pub used: f64,
    pub limit: f64,
    /// What is counted, such as `requests` or `tokens`.
    pub unit: String,
}

/// How near a limit is to being reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Severity {
    Normal,
    Warning,
    Critical,
}

impl Severity {
    /// The severity of a limit `percent` used, for an agent that does not
    /// grade its limits itself.
    pub fn of_percent(percent: f64) -> Self {
        if percent >= 90.0 {
            Self::Critical
        } else if percent >= 80.0 {
            Self::Warning
        } else {
            Self::Normal
        }
    }
}

/// An account whose limits are asked for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Account {
    /// The agent, by the name acp-adapter runs it under: `claude`, `codex`,
    /// …
    pub agent: String,
    /// The directory the agent keeps the login in, as its own environment
    /// variable names it (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`), over the same
    /// variable in [`Self::env`]; the agent's own choice when neither sets
    /// it.
    pub home: Option<PathBuf>,
    /// The agent's program; its usual name, looked up on `PATH`, when unset.
    pub program: Option<PathBuf>,
    /// The environment the agent is run with, over the inherited one, as
    /// its sessions are run ([`crate::command::Env`]).
    pub env: crate::command::Env,
}

impl Account {
    /// The account `agent` uses by default, with the program on `PATH`.
    pub fn new(agent: impl Into<String>) -> Self {
        Self {
            agent: agent.into(),
            ..Self::default()
        }
    }
}

/// Why an account's limits were not read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsageError {
    /// acp-adapter cannot read this agent's limits.
    Unsupported,
    /// The agent did not say: it could not be run, is not signed in, or
    /// did not answer in time.
    Failed(String),
}

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => f.write_str("the agent's usage limits cannot be read"),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for UsageError {}

/// Whether acp-adapter can read `agent`'s usage limits.
pub fn supported(agent: &str) -> bool {
    matches!(agent, "claude" | "codex")
}

/// Reads `account`'s usage limits without a session: the agent is asked
/// through its own means, and no turn runs.
pub async fn read(account: &Account) -> Result<AccountUsage, UsageError> {
    let program = |name: &str| {
        account
            .program
            .clone()
            .unwrap_or_else(|| PathBuf::from(name))
    };
    let (home, env) = (account.home.as_deref(), &account.env);
    match account.agent.as_str() {
        "claude" => {
            crate::claude::process::read_usage(&program("claude"), home, env, READ_TIMEOUT).await
        }
        "codex" => {
            crate::codex::process::read_usage(&program("codex"), home, env, READ_TIMEOUT).await
        }
        _ => Err(UsageError::Unsupported),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn an_account_s_limits_are_told_in_the_shape_clients_read() {
        let usage = AccountUsage {
            agent: "claude".into(),
            account: Some("/home/me/.claude".into()),
            limits: vec![
                UsageLimit {
                    label: "5h".into(),
                    window: Window::Rolling { minutes: 300 },
                    percent: 42.5,
                    amount: None,
                    resets_at: Some(1_796_000_000_000),
                    severity: Severity::Normal,
                },
                UsageLimit {
                    label: "Daily requests".into(),
                    window: Window::Calendar {
                        period: Period::Day,
                    },
                    percent: 12.0,
                    amount: Some(Amount {
                        used: 120.0,
                        limit: 1000.0,
                        unit: "requests".into(),
                    }),
                    resets_at: None,
                    severity: Severity::Warning,
                },
            ],
        };
        assert_eq!(
            serde_json::to_value(&usage).unwrap(),
            json!({
                "agent": "claude",
                "account": "/home/me/.claude",
                "limits": [
                    {
                        "label": "5h",
                        "window": { "type": "rolling", "minutes": 300 },
                        "percent": 42.5,
                        "resetsAt": 1_796_000_000_000_u64,
                        "severity": "normal",
                    },
                    {
                        "label": "Daily requests",
                        "window": { "type": "calendar", "period": "day" },
                        "percent": 12.0,
                        "amount": { "used": 120.0, "limit": 1000.0, "unit": "requests" },
                        "severity": "warning",
                    },
                ],
            })
        );
    }

    #[test]
    fn a_window_the_agent_does_not_describe_is_unknown() {
        assert_eq!(
            serde_json::to_value(Window::Unknown).unwrap(),
            json!({ "type": "unknown" })
        );
    }

    #[test]
    fn an_ungraded_limit_is_a_warning_from_80_percent_and_critical_from_90() {
        assert_eq!(Severity::of_percent(79.9), Severity::Normal);
        assert_eq!(Severity::of_percent(80.0), Severity::Warning);
        assert_eq!(Severity::of_percent(90.0), Severity::Critical);
        assert_eq!(Severity::of_percent(120.0), Severity::Critical);
    }

    #[tokio::test]
    async fn an_agent_acp_adapter_cannot_read_is_unsupported_not_limitless() {
        assert!(!supported("an-agent-of-its-own"));
        assert_eq!(
            read(&Account::new("an-agent-of-its-own")).await,
            Err(UsageError::Unsupported)
        );
    }

    #[tokio::test]
    async fn agents_that_tell_no_limits_themselves_are_unsupported_without_being_run() {
        for agent in ["gemini", "qwen", "opencode", "goose", "pi", "acp"] {
            assert!(!supported(agent), "{agent}");
            // A program that does not exist: nothing is run to answer.
            let account = Account {
                program: Some("/nonexistent/agent".into()),
                ..Account::new(agent)
            };
            assert_eq!(
                read(&account).await,
                Err(UsageError::Unsupported),
                "{agent}"
            );
        }
    }
}
