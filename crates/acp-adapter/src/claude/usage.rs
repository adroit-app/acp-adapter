//! How much of the account's usage limits is used, as Claude Code says it.
//! Pure: Claude Code is asked with a `get_usage` control request, the data
//! its `/usage` command shows, and its answer is read here.
//!
//! `get_usage` is marked experimental in the Agent SDK's types. A Claude
//! Code that answers otherwise leaves the limits unread rather than
//! guessed.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::claude::translate::millis;
use crate::usage::{Severity, UsageLimit, Window};

/// The id acp-adapter's `get_usage` requests carry, which their answers
/// echo.
pub const REQUEST_ID: &str = "acp-adapter-usage";

/// The control request that asks for the limits: never a user message, so
/// no turn runs. It leaves out the scan of local transcripts Claude Code
/// would otherwise make to attribute the usage.
pub fn request() -> Value {
    json!({
        "type": "control_request",
        "request_id": REQUEST_ID,
        "request": { "subtype": "get_usage", "skip_behaviors": true },
    })
}

/// What Claude Code answered to [`request`]: the limits, or why there are
/// none to tell. `None` for any other message.
pub fn answer(message: &Value) -> Option<Result<Vec<UsageLimit>, String>> {
    let response = &message["response"];
    if message["type"] != "control_response" || response["request_id"] != REQUEST_ID {
        return None;
    }
    if response["subtype"] != "success" {
        let error = response["error"]
            .as_str()
            .unwrap_or("Claude Code refused to tell its usage");
        return Some(Err(error.to_string()));
    }
    Some(Ok(limits(&response["response"])))
}

/// The limits a `get_usage` answer lists: the rows the plan's usage
/// endpoint gave, in its order, or, from a Claude Code that does not pass
/// them on, its named windows.
pub fn limits(answer: &Value) -> Vec<UsageLimit> {
    let limits = &answer["rate_limits"];
    match limits["limits"].as_array() {
        Some(rows) => rows.iter().filter_map(row).collect(),
        None => windows(limits),
    }
}

/// The window of a row of the kind Claude Code names it.
fn window_of(kind: &str) -> Window {
    match kind {
        "session" => Window::Rolling { minutes: 5 * 60 },
        kind if kind.starts_with("weekly") => Window::Rolling {
            minutes: 7 * 24 * 60,
        },
        _ => Window::Unknown,
    }
}

fn row(row: &Value) -> Option<UsageLimit> {
    let kind = row["kind"].as_str()?;
    // The precise figure is the one for display; the server grades the
    // row itself, so the rounded one decides nothing here.
    let percent = row["percent_precise"]
        .as_f64()
        .or_else(|| row["percent"].as_f64())?;
    let scope = ["model", "surface"]
        .iter()
        .find_map(|key| row["scope"][key]["display_name"].as_str());
    let label = match (kind, scope) {
        ("session", _) => "5h".to_string(),
        ("weekly_all", _) => "Weekly".to_string(),
        (_, Some(scope)) if kind.starts_with("weekly") => format!("Weekly ({scope})"),
        (kind, Some(scope)) => format!("{kind} ({scope})"),
        (kind, None) => kind.to_string(),
    };
    let severity = match row["severity"].as_str() {
        Some("normal") => Severity::Normal,
        Some("warning") => Severity::Warning,
        Some(_) => Severity::Critical,
        None => Severity::of_percent(percent),
    };
    Some(UsageLimit {
        label,
        window: window_of(kind),
        percent,
        amount: None,
        resets_at: row["resets_at"].as_str().and_then(instant),
        severity,
    })
}

/// The named windows of an answer without rows.
fn windows(limits: &Value) -> Vec<UsageLimit> {
    let named = [
        ("five_hour", "5h", "session"),
        ("seven_day", "Weekly", "weekly_all"),
        ("seven_day_opus", "Weekly (Opus)", "weekly_scoped"),
        ("seven_day_sonnet", "Weekly (Sonnet)", "weekly_scoped"),
    ]
    .into_iter()
    .map(|(key, label, kind)| (label.to_string(), kind, &limits[key]));
    let scoped = limits["model_scoped"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|window| {
            let name = window["display_name"].as_str()?;
            Some((format!("Weekly ({name})"), "weekly_scoped", window))
        });
    named
        .chain(scoped)
        .filter_map(|(label, kind, window)| {
            let percent = window["utilization_precise"]
                .as_f64()
                .or_else(|| window["utilization"].as_f64())?;
            Some(UsageLimit {
                label,
                window: window_of(kind),
                percent,
                amount: None,
                resets_at: window["resets_at"].as_str().and_then(instant),
                severity: Severity::of_percent(percent),
            })
        })
        .collect()
}

/// An RFC 3339 time with any offset (`2026-10-22T14:00:00+00:00`), in
/// milliseconds since the epoch.
fn instant(time: &str) -> Option<u64> {
    if time.ends_with(['Z', 'z']) {
        return millis(&time.replace('z', "Z"));
    }
    let at = time
        .rfind(['+', '-'])
        .filter(|at| time[..*at].contains('T'))?;
    let (clock, offset) = time.split_at(at);
    let (hours, minutes) = offset[1..].split_once(':')?;
    let seconds = hours.parse::<i64>().ok()? * 3600 + minutes.parse::<i64>().ok()? * 60;
    let utc = i64::try_from(millis(&format!("{clock}Z"))?).ok()?;
    let shifted = if offset.starts_with('-') {
        utc + seconds * 1000
    } else {
        utc - seconds * 1000
    };
    u64::try_from(shifted).ok()
}

/// Which login the limits are of: the configuration directory Claude Code
/// keeps it in, `home` or, without one, Claude Code's own choice.
pub fn account(home: Option<&Path>) -> Option<String> {
    home.map(Path::to_path_buf)
        .or_else(|| crate::claude::transcript::config_dir(&[]))
        .map(|dir: PathBuf| dir.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn success(response: Value) -> Value {
        json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": REQUEST_ID, "response": response },
        })
    }

    /// Cut down from what Claude Code 2.1.303 answered for a Max account.
    fn max_account() -> Value {
        json!({
            "subscription_type": "max",
            "rate_limits_available": true,
            "rate_limits": {
                "five_hour": { "utilization": 3, "resets_at": "2026-10-19T19:19:59.661431+00:00" },
                "limits": [
                    { "kind": "session", "group": "session", "percent": 3, "severity": "normal",
                      "resets_at": "2026-10-19T19:19:59.661431+00:00", "scope": null, "is_active": false },
                    { "kind": "weekly_all", "group": "weekly", "percent": 86, "severity": "warning",
                      "resets_at": "2026-10-22T13:59:59.661454+00:00", "scope": null, "is_active": true },
                    { "kind": "weekly_scoped", "group": "weekly", "percent": 0, "severity": "normal",
                      "resets_at": "2026-10-22T14:00:00+00:00",
                      "scope": { "model": { "id": null, "display_name": "Fable" }, "surface": null },
                      "is_active": false },
                ],
            },
        })
    }

    #[test]
    fn the_request_asks_for_usage_alone_without_the_transcript_scan() {
        let request = request();
        assert_eq!(request["type"], "control_request");
        assert_eq!(request["request_id"], REQUEST_ID);
        assert_eq!(request["request"]["subtype"], "get_usage");
        assert_eq!(request["request"]["skip_behaviors"], true);
    }

    #[test]
    fn the_rows_of_the_plan_s_usage_are_the_limits_in_their_order() {
        assert_eq!(
            answer(&success(max_account())),
            Some(Ok(vec![
                UsageLimit {
                    label: "5h".into(),
                    window: Window::Rolling { minutes: 300 },
                    percent: 3.0,
                    amount: None,
                    resets_at: Some(1_792_437_599_661),
                    severity: Severity::Normal,
                },
                UsageLimit {
                    label: "Weekly".into(),
                    window: Window::Rolling { minutes: 10_080 },
                    percent: 86.0,
                    amount: None,
                    resets_at: Some(1_792_677_599_661),
                    severity: Severity::Warning,
                },
                UsageLimit {
                    label: "Weekly (Fable)".into(),
                    window: Window::Rolling { minutes: 10_080 },
                    percent: 0.0,
                    amount: None,
                    resets_at: Some(1_792_677_600_000),
                    severity: Severity::Normal,
                },
            ]))
        );
    }

    #[test]
    fn a_row_scoped_to_a_surface_is_named_after_it_and_one_of_a_new_kind_keeps_its_kind() {
        let got = limits(&json!({ "rate_limits": { "limits": [
            { "kind": "weekly_scoped", "percent": 5, "severity": "normal",
              "scope": { "model": null, "surface": { "display_name": "Cowork" } } },
            { "kind": "monthly_all", "percent": 12.5, "severity": "exceeded" },
        ] } }));
        assert_eq!(got[0].label, "Weekly (Cowork)");
        assert_eq!(got[1].label, "monthly_all");
        assert_eq!(got[1].window, Window::Unknown);
        assert_eq!(got[1].resets_at, None);
        assert_eq!(got[1].severity, Severity::Critical);
    }

    #[test]
    fn a_row_without_a_kind_or_a_percent_is_passed_over() {
        let got = limits(&json!({ "rate_limits": { "limits": [
            { "percent": 3, "severity": "normal" },
            { "kind": "session", "severity": "normal" },
            { "kind": "weekly_all", "percent": 1, "severity": "normal" },
        ] } }));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].label, "Weekly");
    }

    #[test]
    fn without_rows_the_named_windows_are_the_limits_graded_by_their_use() {
        let got = limits(&json!({ "rate_limits": {
            "five_hour": { "utilization": 85, "resets_at": "1970-01-01T00:00:01Z" },
            "seven_day": { "utilization": null, "resets_at": null },
            "seven_day_opus": null,
            "model_scoped": [{ "display_name": "Fable", "utilization": 2, "resets_at": null }],
        } }));
        assert_eq!(
            got,
            [
                UsageLimit {
                    label: "5h".into(),
                    window: Window::Rolling { minutes: 300 },
                    percent: 85.0,
                    amount: None,
                    resets_at: Some(1000),
                    severity: Severity::Warning,
                },
                UsageLimit {
                    label: "Weekly (Fable)".into(),
                    window: Window::Rolling { minutes: 10_080 },
                    percent: 2.0,
                    amount: None,
                    resets_at: None,
                    severity: Severity::Normal,
                },
            ]
        );
    }

    #[test]
    fn an_account_without_plan_limits_has_none() {
        let got = answer(&success(json!({
            "subscription_type": null, "rate_limits_available": false, "rate_limits": null,
        })));
        assert_eq!(got, Some(Ok(Vec::new())));
    }

    #[test]
    fn a_refusal_is_an_error_and_other_messages_are_no_answer() {
        let refused = json!({
            "type": "control_response",
            "response": { "subtype": "error", "request_id": REQUEST_ID, "error": "Unknown subtype" },
        });
        assert_eq!(answer(&refused), Some(Err("Unknown subtype".into())));
        let other = json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": "x", "response": {} },
        });
        assert_eq!(answer(&other), None);
        assert_eq!(
            answer(&json!({ "type": "system", "subtype": "init" })),
            None
        );
    }

    #[test]
    fn reset_times_are_read_in_any_offset_to_the_millisecond() {
        assert_eq!(instant("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(instant("1970-01-01T09:00:00+09:00"), Some(0));
        assert_eq!(
            instant("2026-10-22T09:00:00.5-05:00"),
            Some(1_792_677_600_500)
        );
        assert_eq!(
            instant("2026-10-22T14:00:00+00:00"),
            Some(1_792_677_600_000)
        );
        assert_eq!(instant("2026-10-22T14:00:00"), None);
        assert_eq!(instant("tomorrow"), None);
    }

    #[test]
    fn the_account_is_the_configuration_directory_given() {
        assert_eq!(
            account(Some(Path::new("/home/me/.claude-work"))),
            Some("/home/me/.claude-work".into())
        );
    }

    /// What Claude Code answered for a Max account, its identifiers left out.
    fn captured() -> Value {
        serde_json::from_str(include_str!("../../tests/fixtures/claude/get-usage.json")).unwrap()
    }

    #[test]
    fn a_captured_answer_gives_the_weekly_limits_to_the_tenth_of_a_percent() {
        let weekly = UsageLimit {
            label: "Weekly".into(),
            window: Window::Rolling { minutes: 10_080 },
            percent: 57.4,
            amount: None,
            resets_at: Some(1_796_911_200_226),
            severity: Severity::Normal,
        };
        let fable = UsageLimit {
            label: "Weekly (Fable)".into(),
            percent: 0.0,
            resets_at: Some(1_796_911_200_000),
            ..weekly.clone()
        };
        assert_eq!(limits(&captured()), [weekly.clone(), fable.clone()]);
        // A Claude Code that does not pass the rows on says the same through
        // its named windows.
        let mut windows_only = captured();
        windows_only["rate_limits"]["limits"] = Value::Null;
        assert_eq!(limits(&windows_only), [weekly, fable]);
    }
}
