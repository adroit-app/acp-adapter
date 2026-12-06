//! How much of the account's usage limits is used, as Codex's app server
//! says it. Pure: the app server is asked `account/rateLimits/read`, and its
//! answer is read here.
//!
//! The shapes follow the app-server schema (`GetAccountRateLimitsResponse`,
//! `RateLimitSnapshot`, `RateLimitWindow`).

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::usage::{Severity, UsageLimit, Window};

/// The method that reads the limits. It starts no turn.
pub const METHOD: &str = "account/rateLimits/read";

/// The notification that says the limits moved. It may tell only some of
/// them, so the limits are read again on it.
pub const UPDATED: &str = "account/rateLimits/updated";

/// The limits an `account/rateLimits/read` result lists: each bucket's
/// primary and secondary windows, from the buckets by limit id when the
/// app server gives them, else from its single bucket. A bucket is named
/// after its limit when there are several.
pub fn limits(result: &Value) -> Vec<UsageLimit> {
    let buckets: Vec<&Value> = match result["rateLimitsByLimitId"].as_object() {
        Some(buckets) if !buckets.is_empty() => {
            let mut ids: Vec<&String> = buckets.keys().collect();
            // The map has no order of its own; Codex's own limit comes first.
            ids.sort_by_key(|id| (id.as_str() != "codex", id.as_str()));
            ids.into_iter().map(|id| &buckets[id]).collect()
        }
        _ => vec![&result["rateLimits"]],
    };
    let named = buckets.len() > 1;
    buckets
        .into_iter()
        .flat_map(|bucket| {
            let name = named
                .then(|| bucket["limitName"].as_str().or(bucket["limitId"].as_str()))
                .flatten();
            ["primary", "secondary"]
                .into_iter()
                .filter_map(move |key| window(&bucket[key], name))
        })
        .collect()
}

fn window(window: &Value, name: Option<&str>) -> Option<UsageLimit> {
    let percent = window["usedPercent"].as_f64()?;
    let minutes = window["windowDurationMins"]
        .as_u64()
        .filter(|minutes| *minutes > 0);
    let span = match minutes {
        Some(10_080) => "Weekly".to_string(),
        Some(minutes) if minutes % 1440 == 0 => format!("{}d", minutes / 1440),
        Some(minutes) if minutes % 60 == 0 => format!("{}h", minutes / 60),
        Some(minutes) => format!("{minutes}m"),
        None => "Limit".to_string(),
    };
    Some(UsageLimit {
        label: match name {
            Some(name) => format!("{span} ({name})"),
            None => span,
        },
        window: match minutes {
            Some(minutes) => Window::Rolling { minutes },
            None => Window::Unknown,
        },
        percent,
        amount: None,
        resets_at: window["resetsAt"]
            .as_u64()
            .and_then(|seconds| seconds.checked_mul(1000)),
        severity: Severity::of_percent(percent),
    })
}

/// Whether an `account/read` result is of an account signed in with an
/// API key, which has no plan limits.
pub fn api_key(account: &Value) -> bool {
    account["account"]["type"] == "apiKey"
}

/// The environment variable that names the directory Codex keeps its login
/// and threads in.
pub const HOME_VAR: &str = "CODEX_HOME";

/// Which login the limits are of: the directory Codex keeps it in, `home`
/// or, without one, Codex's own choice (`CODEX_HOME`, else `~/.codex`).
pub fn account(home: Option<&Path>) -> Option<String> {
    home.map(Path::to_path_buf)
        .or_else(|| std::env::var_os(HOME_VAR).map(PathBuf::from))
        .or_else(|| std::env::home_dir().map(|home| home.join(".codex")))
        .map(|dir| dir.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn a_bucket_s_windows_keep_their_length_use_and_reset_time() {
        let got = limits(&json!({ "rateLimits": {
            "limitId": "codex",
            "primary": { "usedPercent": 23, "windowDurationMins": 300, "resetsAt": 1_792_500_000_u64 },
            "secondary": { "usedPercent": 92, "windowDurationMins": 10_080, "resetsAt": 1_792_600_000_u64 },
        } }));
        assert_eq!(
            got,
            [
                UsageLimit {
                    label: "5h".into(),
                    window: Window::Rolling { minutes: 300 },
                    percent: 23.0,
                    amount: None,
                    resets_at: Some(1_792_500_000_000),
                    severity: Severity::Normal,
                },
                UsageLimit {
                    label: "Weekly".into(),
                    window: Window::Rolling { minutes: 10_080 },
                    percent: 92.0,
                    amount: None,
                    resets_at: Some(1_792_600_000_000),
                    severity: Severity::Critical,
                },
            ]
        );
    }

    #[test]
    fn several_buckets_are_named_after_their_limits_codex_s_own_first() {
        let bucket = |id: &str, name: &str| {
            json!({ "limitId": id, "limitName": name,
                    "primary": { "usedPercent": 85, "windowDurationMins": 60, "resetsAt": null } })
        };
        let got = limits(&json!({
            "rateLimits": bucket("codex", "Codex"),
            "rateLimitsByLimitId": { "other": bucket("other", "Other model"), "codex": bucket("codex", "Codex") },
        }));
        let labels: Vec<_> = got.iter().map(|limit| limit.label.as_str()).collect();
        assert_eq!(labels, ["1h (Codex)", "1h (Other model)"]);
        assert_eq!(got[0].severity, Severity::Warning);
        assert_eq!(got[0].resets_at, None);
    }

    #[test]
    fn one_bucket_by_limit_id_is_not_named_and_not_repeated() {
        let bucket = json!({ "limitId": "codex", "limitName": "Codex",
                             "primary": { "usedPercent": 1, "windowDurationMins": 300 } });
        let got =
            limits(&json!({ "rateLimits": bucket, "rateLimitsByLimitId": { "codex": bucket } }));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].label, "5h");
    }

    #[test]
    fn a_window_of_no_stated_length_is_unknown_and_an_absent_window_is_no_limit() {
        let got = limits(&json!({ "rateLimits": {
            "primary": { "usedPercent": 5, "windowDurationMins": null },
            "secondary": null,
        } }));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].window, Window::Unknown);
        assert_eq!(
            limits(&json!({ "rateLimits": { "primary": null, "secondary": null } })),
            []
        );
    }

    #[test]
    fn an_api_key_account_is_told_apart() {
        assert!(api_key(&json!({ "account": { "type": "apiKey" } })));
        assert!(!api_key(
            &json!({ "account": { "type": "chatgpt", "email": "a@example.com", "planType": "plus" } })
        ));
    }

    #[test]
    fn a_captured_answer_with_only_a_weekly_primary_gives_one_weekly_limit() {
        // What Codex answered for a ChatGPT account, its identifiers left out.
        let captured: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/codex/rate-limits-read.json"
        ))
        .unwrap();
        assert_eq!(
            limits(&captured),
            [UsageLimit {
                label: "Weekly".into(),
                window: Window::Rolling { minutes: 10_080 },
                percent: 8.0,
                amount: None,
                resets_at: Some(1_796_888_973_000),
                severity: Severity::Normal,
            }]
        );
    }

    #[test]
    fn the_account_is_the_codex_home_given() {
        assert_eq!(
            account(Some(Path::new("/home/me/.codex-work"))),
            Some("/home/me/.codex-work".into())
        );
    }
}
