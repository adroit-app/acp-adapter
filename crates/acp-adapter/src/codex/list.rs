//! Codex's threads as `session/list` lists them, from `thread/list`.

use std::path::PathBuf;

use crate::acp::v1::schema::SessionInfo;
use crate::adapter::{ListQuery, SessionPage};
use serde_json::{Value, json};

use crate::codex::items::task_title;

/// How many threads a page lists.
const PAGE: u64 = 50;

/// The parameters of `thread/list` for `query`: most recently updated
/// first.
pub fn params(query: &ListQuery) -> Value {
    let mut params = json!({ "limit": PAGE, "sortKey": "updated_at", "sortDirection": "desc" });
    if let Some(cwd) = &query.cwd {
        params["cwd"] = json!(cwd);
    }
    if let Some(cursor) = &query.cursor {
        params["cursor"] = json!(cursor);
    }
    params
}

/// The page a `thread/list` result lists. A thread is titled by its name,
/// or else the first line of its first message.
pub fn page(result: &Value) -> SessionPage {
    let sessions = result["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|thread| {
            let id = thread["id"].as_str()?;
            let cwd = PathBuf::from(thread["cwd"].as_str()?);
            let title = thread["name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .or_else(|| thread["preview"].as_str().and_then(task_title));
            let updated = thread["updatedAt"].as_u64().map(rfc3339);
            Some(
                SessionInfo::new(id.to_string(), cwd)
                    .title(title)
                    .updated_at(updated),
            )
        })
        .collect();
    SessionPage {
        sessions,
        next_cursor: result["nextCursor"].as_str().map(str::to_string),
    }
}

/// Seconds since the epoch as an RFC 3339 time in UTC.
pub fn rfc3339(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    // The civil date of a day count, by the days-to-civil algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn threads_are_listed_most_recent_first_in_the_directory_asked_for() {
        let query = ListQuery {
            cwd: Some(PathBuf::from("/work")),
            cursor: Some("c2".into()),
        };
        assert_eq!(
            params(&query),
            json!({ "limit": 50, "sortKey": "updated_at", "sortDirection": "desc", "cwd": "/work", "cursor": "c2" })
        );
    }

    #[test]
    fn a_thread_is_titled_by_its_name_or_its_first_message() {
        let listed = page(&json!({ "data": [
            { "id": "t1", "cwd": "/work", "name": "Release prep", "preview": "x", "updatedAt": 1796489629 },
            { "id": "t2", "cwd": "/work", "name": null, "preview": "Fix the test\nIt fails", "updatedAt": 0 },
        ], "nextCursor": "c2" }));
        assert_eq!(listed.sessions[0].title.as_deref(), Some("Release prep"));
        assert_eq!(listed.sessions[1].title.as_deref(), Some("Fix the test"));
        assert_eq!(
            listed.sessions[1].updated_at.as_deref(),
            Some("1970-01-01T00:00:00Z")
        );
        assert_eq!(listed.next_cursor.as_deref(), Some("c2"));
    }

    #[test]
    fn times_are_rfc_3339_in_utc() {
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339(1_796_489_629), "2026-12-05T16:53:49Z");
    }
}
