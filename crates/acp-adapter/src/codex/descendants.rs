//! The processes an app server started, found while it still runs: a command
//! runs in a session of its own, so no signal to the app server or its
//! process group reaches it.

use std::collections::HashMap;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

/// How long listing the processes may take.
const LIST_TIMEOUT: Duration = Duration::from_secs(1);

/// Kills every process `ancestor` started that still runs under it, and stops
/// `ancestor`, a child of this program that it has not reaped, for the caller
/// to kill. One that detached itself from its parent is not found.
pub async fn kill(ancestor: u32) {
    let Ok(ancestor) = libc::pid_t::try_from(ancestor) else {
        return;
    };
    // Stopped, it starts no command that the listing misses, and reaps none
    // whose id another process could take before it is killed.
    // SAFETY: `kill` takes no pointer and touches no memory.
    unsafe { libc::kill(ancestor, libc::SIGSTOP) };
    let listing = Command::new("ps")
        .args(["-A", "-o", "pid=", "-o", "ppid="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let listed = match tokio::time::timeout(LIST_TIMEOUT, listing).await {
        Ok(Ok(listed)) if listed.status.success() => listed,
        _ => {
            tracing::warn!("could not list what Codex's app server left running");
            return;
        }
    };
    for pid in descendants(ancestor, &String::from_utf8_lossy(&listed.stdout)) {
        // SAFETY: `kill` takes no pointer and touches no memory.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

/// The processes under `ancestor` in `listed`, a line of `pid ppid` for each
/// process; each comes before its own children, so that none goes on to its
/// next step while they are killed in order.
fn descendants(ancestor: libc::pid_t, listed: &str) -> Vec<libc::pid_t> {
    let mut children: HashMap<libc::pid_t, Vec<libc::pid_t>> = HashMap::new();
    for line in listed.lines() {
        let mut fields = line.split_whitespace().map(str::parse);
        if let (Some(Ok(pid)), Some(Ok(parent))) = (fields.next(), fields.next()) {
            children.entry(parent).or_default().push(pid);
        }
    }
    let mut found = children.remove(&ancestor).unwrap_or_default();
    let mut next = 0;
    while let Some(pid) = found.get(next) {
        found.extend(children.remove(pid).unwrap_or_default());
        next += 1;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_runs_under_the_ancestor_is_found_parents_first() {
        let listed = "    1     0\n   10     1\n   30    20\n   20    10\n   21    10\n   40     1\n   41    40\n";
        assert_eq!(descendants(10, listed), [20, 21, 30]);
    }

    #[test]
    fn nothing_is_found_under_a_process_that_is_not_listed() {
        assert!(descendants(99, "1 0\n10 1\nnot a line\n").is_empty());
    }
}
