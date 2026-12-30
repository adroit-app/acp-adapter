//! Native task membership and lifecycle together guard work outside the prompt.

use crate::acp::v2::schema::{
    BackgroundSubagent, BackgroundTerminal, BackgroundWork, OtherBackgroundWork,
};
use crate::adapter::session::unreported_work;
use crate::claude::translate::{millis, task_usage};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const MAX_TASKS: usize = 1024;
const MAX_RUNS: usize = 16 * MAX_TASKS;

#[derive(Clone, Debug)]
struct Task {
    run: Option<String>,
    description: Option<String>,
    kind: Option<String>,
    backgrounded: Option<bool>,
    listed: bool,
    paused: bool,
    started: Option<u64>,
    progress: Option<Value>,
}

/// What a progress frame says the task is doing now.
fn progress(value: &Value) -> Option<Value> {
    if value["subtype"] != "task_progress" {
        return None;
    }
    let mut progress = serde_json::Map::new();
    if let Some(summary) = value["summary"].as_str() {
        progress.insert("summary".into(), json!(clip(summary, 256)));
    }
    if let Some(tool) = value["last_tool_name"].as_str() {
        progress.insert("lastTool".into(), json!(clip(tool, 256)));
    }
    let usage = task_usage(&value["usage"]);
    if !usage.is_empty() {
        progress.insert("usage".into(), Value::Object(usage));
    }
    (!progress.is_empty()).then_some(Value::Object(progress))
}

fn clip(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

impl Task {
    fn read(value: &Value, backgrounded: Option<bool>) -> Self {
        Self {
            run: value["run_id"]
                .as_str()
                .filter(|id| id.len() <= 512)
                .map(str::to_string),
            description: value["description"].as_str().map(|s| clip(s, 256)),
            kind: value["task_type"].as_str().map(|s| clip(s, 64)),
            backgrounded: value["is_backgrounded"].as_bool().or(backgrounded),
            listed: false,
            paused: value["status"] == "paused",
            started: value["start_time"].as_u64(),
            progress: progress(value),
        }
    }
    fn work(&self, id: &str, child: Option<&str>, terminal: bool) -> BackgroundWork {
        if terminal {
            return BackgroundWork::Terminal(BackgroundTerminal::new(id.to_string()));
        }
        if let Some(child) = child {
            return BackgroundWork::Subagent(BackgroundSubagent::new(child.to_string()));
        }
        let mut fields = vec![("taskId".into(), json!(id))];
        if let Some(run) = &self.run {
            fields.push(("runId".into(), json!(run)));
        }
        if let Some(description) = &self.description {
            fields.push(("description".into(), json!(description)));
        }
        if let Some(kind) = &self.kind {
            fields.push(("taskType".into(), json!(kind)));
        }
        if let Some(progress) = &self.progress {
            fields.push(("progress".into(), progress.clone()));
        }
        if let Some(started) = self.started {
            fields.push((
                "_meta".into(),
                json!({ "acpAdapter": { "startedAt": started } }),
            ));
        }
        BackgroundWork::Other(OtherBackgroundWork::new(
            "_acp-adapter/task",
            fields.into_iter().collect(),
        ))
    }
}

// Only a terminal frame proves that work ended; inventory omission may
// precede a pause notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Active,
    Finished,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Evidence {
    Start,
    Progress,
    Live,
    Finished,
}

#[derive(Debug, Default)]
pub(super) struct Background {
    lifecycle: BTreeMap<String, Task>,
    /// The child session of each task that is a subagent's.
    children: BTreeMap<String, String>,
    /// The tasks shown as terminals of their own. Each stays listed until
    /// its notification, which tells its exit.
    terminals: std::collections::BTreeSet<String>,
    runs: BTreeMap<String, (Option<String>, End)>,
    known: bool,
    observed: bool,
    /// A frame could not be placed on any task. Claude Code being idle again
    /// with a readable inventory that names only tracked work proves nothing
    /// runs unseen; see [`Self::regain`].
    unplaced: bool,
    /// Idle was told after the last unplaced frame.
    settled: bool,
    /// The last inventory could not be read.
    unreadable: bool,
    /// The last inventory listed work the tracker could not place.
    unplaced_listed: bool,
    /// Tasks in a state the tracker does not know, with the latest run so
    /// doubted, until a terminal frame of that run or a later one.
    doubted: BTreeMap<String, Option<String>>,
    /// Work may outlive the process or the session: a process lost while
    /// something could run, or scheduled work whose lifetime is not exposed.
    lost: bool,
    native_running: bool,
    /// Claude Code runs a turn of its main conversation, as far as it said.
    /// It stays in the running state after one while a subagent works on.
    in_native_turn: bool,
    reported: Option<Vec<BackgroundWork>>,
}

fn same_or_unknown_run(left: &Option<String>, right: &Option<String>) -> bool {
    left.is_none() || right.is_none() || left == right
}

fn active(status: &Value) -> bool {
    matches!(status.as_str(), Some("pending" | "running" | "paused"))
}

fn terminal(status: &Value) -> bool {
    matches!(
        status.as_str(),
        Some("completed" | "failed" | "stopped" | "killed")
    )
}

fn supported(version: &str) -> bool {
    crate::claude::version::at_least(version, (2, 1, 203))
}

impl Background {
    /// The task `task` is the subagent whose child session is `child`.
    pub(super) fn subagent(&mut self, task: &str, child: &str) {
        if self.children.len() < MAX_TASKS {
            self.children.insert(task.to_string(), child.to_string());
        }
    }

    /// The task `task` is shown as the terminal of the same id.
    pub(super) fn terminal(&mut self, task: &str) {
        if self.terminals.len() < MAX_TASKS {
            self.terminals.insert(task.to_string());
        }
    }

    /// Whether the task `task` is running as far as Claude Code has said.
    pub(super) fn running(&self, task: &str) -> bool {
        self.lifecycle.contains_key(task)
    }

    /// Whether the last snapshot told still stands.
    pub(super) fn reported(&self) -> bool {
        self.reported.is_some()
    }

    /// The process ended. When nothing could still run, the empty list told
    /// last still stands; otherwise coverage is lost for good, since work
    /// the process left behind would not show in the next one's frames.
    pub(super) fn lost_process(&mut self, foreground: bool) {
        let unaccounted = foreground
            || self.observed && !self.known
            || self.native_running
            || self.unplaced
            || !self.lifecycle.is_empty();
        if unaccounted && !self.lost {
            tracing::debug!(
                foreground,
                native_running = self.native_running,
                unplaced = self.unplaced,
                tasks = self.lifecycle.len(),
                "Claude Code ended while background work could still run"
            );
        }
        self.lost |= unaccounted;
        if unaccounted || self.lost || !self.doubted.is_empty() {
            self.reported = None;
        }
        self.unplaced = false;
        self.settled = false;
        self.unreadable = false;
        self.unplaced_listed = false;
        self.known = false;
        self.observed = false;
        self.native_running = false;
        self.in_native_turn = false;
    }

    fn unplaced(&mut self, value: &Value, why: &'static str) {
        tracing::debug!(
            subtype = value["subtype"].as_str(),
            task = value["task_id"].as_str(),
            why,
            "cannot account for Claude Code's background work"
        );
        self.unplaced = true;
        self.settled = false;
    }

    fn doubt(&mut self, value: &Value) {
        match value["task_id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 512)
        {
            Some(id) if self.doubted.len() < MAX_TASKS || self.doubted.contains_key(id) => {
                tracing::debug!(
                    subtype = value["subtype"].as_str(),
                    task = id,
                    "a Claude Code task is in a state the adapter does not know"
                );
                let run = value["run_id"]
                    .as_str()
                    .or_else(|| value["patch"]["run_id"].as_str())
                    .filter(|run| run.len() <= 512)
                    .map(str::to_string);
                let doubted = self.doubted.entry(id.to_string()).or_default();
                *doubted = doubted.take().max(run);
            }
            _ => self.unplaced(value, "a task in an unknown state"),
        }
    }

    /// Coverage lost to an unplaced frame returns once Claude Code is idle
    /// again, which no foreground work outlives, and its inventory is
    /// readable and names only tracked work. Paused work may be absent from
    /// the inventory, but it is not running, and it resumes with a start
    /// frame the tracker places.
    fn regain(&mut self) {
        if self.unplaced
            && self.settled
            && self.known
            && !self.native_running
            && !self.unreadable
            && !self.unplaced_listed
        {
            tracing::debug!("accounting for Claude Code's background work again");
            self.unplaced = false;
        }
    }

    fn stale(&self, value: &Value) -> bool {
        let Some(id) = value["task_id"].as_str() else {
            return false;
        };
        let Some((latest, ended)) = self.runs.get(id) else {
            return false;
        };
        match (value["run_id"].as_str(), latest.as_deref()) {
            (Some(run), Some(latest)) => run < latest || run == latest && *ended == End::Finished,
            (None, _) => *ended == End::Finished && !self.lifecycle.contains_key(id),
            _ => false,
        }
    }

    fn observe_run(&mut self, value: &Value, evidence: Evidence) -> bool {
        let Some(id) = value["task_id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 512)
        else {
            self.unplaced(value, "a task frame without a task id");
            return false;
        };
        let run = value["run_id"].as_str();
        if value
            .get("run_id")
            .is_some_and(|run| !run.is_null() && !run.is_string())
            || run.is_some_and(|run| run.len() > 512)
            || self.runs.len() >= MAX_RUNS && !self.runs.contains_key(id)
        {
            self.unplaced(value, "an unreadable run id, or too many runs");
            return false;
        }
        let live = self.lifecycle.contains_key(id);
        if let Some((latest, ended)) = self.runs.get(id) {
            match (run, latest.as_deref()) {
                // Native run IDs sort by start order; arrival order can differ.
                (Some(run), Some(latest)) if run < latest => return false,
                (Some(run), Some(latest)) if run == latest && *ended == End::Finished => {
                    return false;
                }
                (None, _) if *ended == End::Finished && !live && evidence != Evidence::Start => {
                    return false;
                }
                (None, _) if *ended == End::Finished && !live && evidence == Evidence::Finished => {
                    return false;
                }
                _ => {}
            }
        }
        if let Some(run) = run {
            if self
                .lifecycle
                .get(id)
                .and_then(|task| task.run.as_deref())
                .is_some_and(|current| current < run)
            {
                self.lifecycle.remove(id);
            }
            self.runs
                .insert(id.to_string(), (Some(run.to_string()), End::Active));
        } else {
            self.runs
                .entry(id.to_string())
                .or_insert((None, End::Active));
        }
        true
    }

    fn add(&mut self, value: &Value, started: bool, listed: bool) {
        let known = value["task_id"]
            .as_str()
            .is_some_and(|id| self.runs.contains_key(id));
        let evidence = if started {
            Evidence::Start
        } else if listed || active(&value["status"]) {
            Evidence::Live
        } else {
            Evidence::Progress
        };
        if !self.observe_run(value, evidence) {
            return;
        }
        let Some(id) = value["task_id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 512)
        else {
            self.unplaced(value, "a task frame without a task id");
            return;
        };
        if self.lifecycle.len() >= MAX_TASKS && !self.lifecycle.contains_key(id) {
            self.unplaced(value, "too many tasks");
            return;
        }
        if value["run_id"].as_str().is_some_and(|id| id.len() > 512) {
            self.unplaced(value, "an unreadable run id");
        }
        let mut task = Task::read(value, listed.then_some(true));
        task.listed = listed;
        if started
            && value["run_id"].as_str().is_none()
            && known
            && !self.lifecycle.contains_key(id)
        {
            self.unplaced(value, "a finished task started again without a run id");
        }
        if let Some(current) = self.lifecycle.get(id)
            && same_or_unknown_run(&current.run, &task.run)
        {
            task.run = task.run.or_else(|| current.run.clone());
            task.description = task.description.or_else(|| current.description.clone());
            task.kind = task.kind.or_else(|| current.kind.clone());
            task.backgrounded = value["is_backgrounded"].as_bool().or(current.backgrounded);
            task.listed |= current.listed;
            if value.get("status").is_none() {
                task.paused = current.paused;
            }
            task.started = task.started.or(current.started);
            task.progress = task.progress.or_else(|| current.progress.clone());
        }
        if started {
            // Claude Code writes the start frame as the task starts; an
            // inventory's own start time, when there is one, is kept first.
            task.started = task
                .started
                .or_else(|| value["written_at"].as_str().and_then(millis));
        }
        self.lifecycle.insert(id.to_string(), task);
    }

    fn ended(&mut self, value: &Value) {
        if !self.observe_run(value, Evidence::Finished) {
            return;
        }
        if let Some(id) = value["task_id"].as_str() {
            // A doubted run ends with its own terminal frame or a later run's;
            // an earlier run's end says nothing about it. A frame naming no
            // run speaks for the task's current run, as everywhere else.
            let run = value["run_id"].as_str();
            if self.doubted.get(id).is_some_and(|doubted| {
                doubted.is_none() || run.is_none() || run >= doubted.as_deref()
            }) {
                self.doubted.remove(id);
            }
            self.lifecycle.remove(id);
            if let Some((_, ended)) = self.runs.get_mut(id) {
                *ended = End::Finished;
            }
        }
    }

    pub(super) fn receive(
        &mut self,
        value: &Value,
        foreground: bool,
    ) -> Option<Option<Vec<BackgroundWork>>> {
        self.observed = true;
        let scheduled = |block: &Value| {
            block["type"] == "tool_use"
                && matches!(
                    block["name"].as_str(),
                    Some("CronCreate" | "ScheduleWakeup" | "RemoteTrigger")
                )
        };
        if value["type"] == "assistant"
            && value["message"]["content"]
                .as_array()
                .is_some_and(|blocks| blocks.iter().any(scheduled))
            || value["type"] == "stream_event" && scheduled(&value["event"]["content_block"])
        {
            // Scheduled work need not appear in the live-task inventory yet.
            if !self.lost {
                tracing::debug!("Claude Code scheduled work whose lifetime is not exposed");
            }
            self.lost = true;
        }
        if value["type"] == "result" {
            self.in_native_turn = false;
        }
        if value["type"] == "system" {
            match value["subtype"].as_str() {
                Some("init") => {
                    self.in_native_turn = true;
                    if value["claude_code_version"].as_str().is_some_and(supported) {
                        // These CLIs emit membership changes, not an initial empty snapshot.
                        self.known = true;
                    }
                }
                Some("task_started") => self.add(value, true, false),
                Some("task_progress") => self.add(value, false, false),
                Some("task_notification") if terminal(&value["status"]) => {
                    if let Some(task) = value["task_id"].as_str() {
                        self.terminals.remove(task);
                    }
                    self.ended(value)
                }
                Some("task_updated")
                    if terminal(&value["patch"]["status"])
                        && value["task_id"]
                            .as_str()
                            .is_some_and(|task| self.terminals.contains(task)) => {}
                Some("task_notification") => {
                    if !self.stale(value) {
                        self.doubt(value);
                    }
                }
                Some("task_updated") if terminal(&value["patch"]["status"]) => self.ended(value),
                Some("task_updated") => {
                    let mut update = value.clone();
                    if let Some(patch) = value["patch"].as_object() {
                        for (key, item) in patch {
                            update[key] = item.clone();
                        }
                    }
                    if self.stale(&update) {
                        return self.snapshot(foreground);
                    }
                    let known = value["task_id"]
                        .as_str()
                        .is_some_and(|id| self.lifecycle.contains_key(id));
                    if update
                        .get("status")
                        .is_some_and(|status| !active(status) && !terminal(status))
                    {
                        self.doubt(value);
                    }
                    if known || active(&update["status"]) {
                        self.add(&update, false, false);
                    }
                }
                Some("background_tasks_changed") => {
                    if let Some(tasks) = value["tasks"]
                        .as_array()
                        .filter(|tasks| tasks.len() <= MAX_TASKS)
                    {
                        // Positive observations add work. Absence alone does not
                        // prove completion, even in a complete native inventory.
                        // An entry the tracker rejects may share the id of a
                        // tracked task, so the id alone does not vouch for it.
                        let mut unplaced_listed = false;
                        for task in tasks {
                            let before = std::mem::take(&mut self.unplaced);
                            self.add(task, false, true);
                            unplaced_listed |= self.unplaced;
                            self.unplaced |= before;
                        }
                        self.unplaced_listed = unplaced_listed
                            || tasks.iter().any(|task| {
                                task["task_id"]
                                    .as_str()
                                    .is_none_or(|id| !self.lifecycle.contains_key(id))
                            });
                        self.unreadable = false;
                        self.known = true;
                    } else {
                        self.unreadable = true;
                        self.unplaced(value, "an unreadable inventory");
                    }
                }
                Some("session_state_changed") => match value["state"].as_str() {
                    Some("idle") => {
                        self.native_running = false;
                        self.in_native_turn = false;
                        self.settled = true;
                    }
                    Some("running" | "requires_action") => {
                        self.native_running = true;
                        self.in_native_turn = true;
                    }
                    _ => self.unplaced(value, "an unknown session state"),
                },
                _ => {}
            }
        }
        self.regain();
        self.snapshot(foreground)
    }

    fn snapshot(&mut self, foreground: bool) -> Option<Option<Vec<BackgroundWork>>> {
        let mut tasks = BTreeMap::new();
        // A foreground task can become detached without another start frame.
        // An inventory alone would lose it in the gap around the turn's result.
        for (id, task) in &self.lifecycle {
            if task.paused || task.listed || task.backgrounded != Some(false) || !foreground {
                tasks.insert(id.clone(), task.clone());
            }
        }
        let mut work: Vec<_> = tasks
            .iter()
            .map(|(id, task)| {
                task.work(
                    id,
                    self.children.get(id).map(String::as_str),
                    self.terminals.contains(id),
                )
            })
            .collect();
        let runs = self.native_running && !foreground;
        if runs && self.in_native_turn {
            work.push(unreported_work("native_running"));
        } else if self.lost || self.unplaced || !self.doubted.is_empty() {
            work.push(unreported_work("uncertain"));
        } else if runs && work.is_empty() {
            work.push(unreported_work("native_running"));
        }
        let work = (self.known || !work.is_empty()).then_some(work);
        if self.reported == work {
            return None;
        }
        self.reported = work.clone();
        Some(work)
    }
}
