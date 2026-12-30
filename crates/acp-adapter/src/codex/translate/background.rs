//! What Codex runs outside the session's turns: the commands it lists, the
//! subagents at work, and a turn of its own.

use std::collections::{BTreeSet, HashSet, VecDeque};

use serde_json::{Value, json};

use super::{Codex, Phase, Step, Tool, error_text};
use crate::acp::v2::schema::{
    BackgroundSubagent, BackgroundToolCall, BackgroundWork, OtherBackgroundWork,
};
use crate::adapter::AgentEvent;
use crate::adapter::session::unreported_work;

/// What the id of a request for the list starts with, before the number of
/// the read it is of.
const READ: &str = "background-";

/// The number of the read `answer` is of, when it is of one.
pub(super) fn read_id(answer: &Value) -> Option<u64> {
    answer["id"].as_str()?.strip_prefix(READ)?.parse().ok()
}

/// Whether `answer` says Codex no longer has the thread asked for.
fn thread_gone(answer: &Value) -> bool {
    answer["error"]["message"]
        .as_str()
        .is_some_and(|message| message.starts_with("thread not found"))
}

fn is_command_of(tool: &Tool, thread: &str) -> bool {
    tool.session.0.as_ref() == thread && tool.item["type"] == "commandExecution"
}

#[derive(Debug, Default)]
pub(super) struct Background {
    /// Whether Codex has listed its commands: one that cannot has no turn's
    /// end wait on a list.
    listable: bool,
    /// The list told last; `None` while the work cannot be accounted for.
    told: Option<Vec<BackgroundWork>>,
    /// The list told last holds only the turn Codex runs on its own, since
    /// what else runs could not be read: without that turn it is not empty.
    unlisted: bool,
    reading: Option<Reading>,
    /// The number of the latest read: an earlier one's answer is out of date.
    reads: u64,
    /// How the session's turn ended, told once the list is read, so that the
    /// session is never idle under a list from before the turn.
    ended: Option<Ended>,
    /// A turn Codex runs that the session did not ask for.
    unasked: Option<String>,
    /// Such a turn that ended while a prompt was being sent, which Codex may
    /// yet say it took into that turn.
    unasked_ended: Option<Value>,
    /// The subagents whose turn runs.
    subagents: HashSet<String>,
}

#[derive(Debug)]
pub(super) enum Ended {
    /// Codex ended this turn.
    Turn(Value),
    /// Codex refused to start one, for this reason.
    Refused(String),
}

/// The commands being listed, thread by thread and page by page.
#[derive(Debug)]
struct Reading {
    /// The threads left to list, from the one being listed.
    threads: VecDeque<String>,
    cursor: Option<String>,
    work: Vec<BackgroundWork>,
    /// The subagents found with a command running.
    subagents: BTreeSet<String>,
}

impl Codex {
    /// Whether a turn of the session's runs, whose commands the list would
    /// not tell from those left running.
    fn busy(&self) -> bool {
        (self.in_turn || self.sending.is_some()) && self.background.ended.is_none()
    }

    /// Keeps how the session's turn ended until the list is read; false when
    /// no list can be.
    pub(super) fn hold(&mut self, ended: Ended, step: &mut Step) -> bool {
        if !self.background.listable {
            return false;
        }
        self.turn = None;
        self.steerable = false;
        self.receptive = false;
        self.background.ended = Some(ended);
        self.read_background(step);
        true
    }

    fn release(&mut self, step: &mut Step) {
        match self.background.ended.take() {
            Some(Ended::Turn(turn)) => self.end_turn(&turn, step),
            Some(Ended::Refused(error)) => self.turn_refused(error, step),
            None => {}
        }
    }

    /// A read under way holds the commands of the turn now starting.
    pub(super) fn forget_reading(&mut self) {
        self.background.reading = None;
        self.background.unasked_ended = None;
    }

    /// What replaying a thread's history left behind runs no longer.
    pub(super) fn forget_replayed(&mut self) {
        self.background.subagents.clear();
    }

    /// Reads what Codex runs, unless a turn of the session's runs.
    pub(super) fn read_background(&mut self, step: &mut Step) {
        if self.phase != Phase::Open || self.busy() {
            return;
        }
        let Some(own) = self.thread.clone() else {
            return;
        };
        let mut threads = VecDeque::from([own]);
        // Codex lists a thread's own commands only, and a subagent's may
        // outlive its turn.
        threads.extend(
            self.children
                .keys()
                .filter(|child| !self.background.subagents.contains(*child) && self.runs(child))
                .cloned(),
        );
        self.background.reads += 1;
        self.background.reading = Some(Reading {
            threads,
            cursor: None,
            work: Vec::new(),
            subagents: BTreeSet::new(),
        });
        self.list(step);
    }

    /// Whether a command of `thread` has started and not ended.
    fn runs(&self, thread: &str) -> bool {
        self.tools.values().any(|tool| is_command_of(tool, thread))
    }

    fn list(&mut self, step: &mut Step) {
        let Some(reading) = &self.background.reading else {
            return;
        };
        let params = json!({ "threadId": reading.threads.front(), "cursor": reading.cursor });
        step.send.push(json!({
            "id": format!("{READ}{}", self.background.reads),
            "method": "thread/backgroundTerminals/list",
            "params": params,
        }));
    }

    /// Codex answered the read numbered `read`.
    pub(super) fn listed(&mut self, read: u64, answer: &Value, step: &mut Step) {
        if let Some(error) = answer.get("error").map(error_text) {
            tracing::debug!(%error, "Codex did not list the commands left running");
        }
        let result = &answer["result"];
        let page = result["data"].as_array();
        self.background.listable |= page.is_some();
        if read != self.background.reads {
            return;
        }
        let Some(mut reading) = self.background.reading.take() else {
            return;
        };
        let Some(thread) = reading.threads.pop_front() else {
            return;
        };
        let next = result["nextCursor"].as_str();
        let page = page.filter(|_| next.is_none() || next != reading.cursor.as_deref());
        if Some(&thread) == self.thread.as_ref() {
            let Some(page) = page else {
                return self.account(None, step);
            };
            reading
                .work
                .extend(page.iter().map(|entry| self.command_work(entry)));
        } else if thread_gone(answer) {
            // Its commands went with it, their ends perhaps never told.
            self.tools.retain(|_, tool| !is_command_of(tool, &thread));
        } else if page.is_none_or(|page| !page.is_empty()) {
            reading.subagents.insert(thread.clone());
        }
        reading.cursor = next.filter(|_| page.is_some()).map(str::to_string);
        if reading.cursor.is_some() {
            reading.threads.push_front(thread);
        }
        if reading.threads.is_empty() {
            self.account(Some(reading), step);
        } else {
            self.background.reading = Some(reading);
            self.list(step);
        }
    }

    /// A command Codex lists: the tool call it started as, which stays in
    /// progress while it runs.
    fn command_work(&self, entry: &Value) -> BackgroundWork {
        let id = entry["itemId"].as_str().unwrap_or_default();
        if self.tools.contains_key(id) {
            return BackgroundWork::ToolCall(BackgroundToolCall::new(id.to_string()));
        }
        BackgroundWork::Other(OtherBackgroundWork::new(
            "_acp-adapter/task",
            [
                ("taskId".to_string(), entry["itemId"].clone()),
                ("description".to_string(), entry["command"].clone()),
            ]
            .into_iter()
            .collect(),
        ))
    }

    /// Tells what was read, or that nothing could be, and then the end of
    /// the turn that waited on it.
    fn account(&mut self, read: Option<Reading>, step: &mut Step) {
        self.background.unlisted = read.is_none();
        let work = read.map(|read| {
            let mut subagents = read.subagents;
            subagents.extend(self.background.subagents.iter().cloned());
            let mut work = read.work;
            work.extend(
                subagents
                    .into_iter()
                    .map(|child| BackgroundWork::Subagent(BackgroundSubagent::new(child))),
            );
            work
        });
        self.tell_with_unasked(work, step);
        self.release(step);
    }

    /// Tells `work` and the turn Codex runs on its own, which it says apart
    /// from the list. A Codex that never listed its commands is told to
    /// account for nothing, that turn included.
    fn tell_with_unasked(&mut self, work: Option<Vec<BackgroundWork>>, step: &mut Step) {
        let work = if self.background.unasked.is_some() && self.background.listable {
            let own = unreported_work("native_running");
            let mut work = work.unwrap_or_default();
            work.retain(|item| *item != own);
            work.push(own);
            Some(work)
        } else {
            work
        };
        self.tell_background(work, step);
    }

    fn tell_background(&mut self, work: Option<Vec<BackgroundWork>>, step: &mut Step) {
        if self.background.told != work {
            self.background.told = work.clone();
            step.events.push(AgentEvent::Background { work });
        }
    }

    /// What Codex runs may have changed.
    pub(super) fn background_changed(&mut self, step: &mut Step) {
        if !self.busy() {
            return self.read_background(step);
        }
        let Some(mut work) = self.background.told.clone() else {
            return;
        };
        let own = unreported_work("native_running");
        work.retain(|item| match item {
            BackgroundWork::ToolCall(call) => self.tools.contains_key(call.tool_call_id.0.as_ref()),
            BackgroundWork::Subagent(child) => {
                let child = child.session_id.0.as_ref();
                self.background.subagents.contains(child) || self.runs(child)
            }
            other => self.background.unasked.is_some() || self.background.unlisted || *other != own,
        });
        self.tell_background(Some(work), step);
    }

    /// Whether a turn of the subagent `thread` runs.
    pub(super) fn subagent_runs(&mut self, thread: &str, runs: bool) {
        if runs {
            self.background.subagents.insert(thread.to_string());
        } else {
            self.background.subagents.remove(thread);
        }
    }

    /// Codex started `turn` on the session's thread; true when the session
    /// did not ask for it.
    pub(super) fn unasked_started(&mut self, turn: Option<&str>, step: &mut Step) -> bool {
        if self.busy() {
            return false;
        }
        self.background.unasked = turn.map(str::to_string);
        self.background.unlisted |= self.background.told.is_none();
        // The list takes round trips to read, and the turn runs meanwhile.
        self.tell_with_unasked(self.background.told.clone(), step);
        self.read_background(step);
        true
    }

    /// The turn Codex runs on its own, unless a prompt sent since may yet be
    /// taken into it, and so name it.
    pub(super) fn unasked_turn(&self) -> Option<String> {
        self.background.unasked.clone().filter(|_| !self.busy())
    }

    /// Codex ended `turn`; true when it was one of its own.
    pub(super) fn unasked_ended(&mut self, turn: &Value, step: &mut Step) -> bool {
        if self.background.unasked.is_none()
            || turn["id"].as_str() != self.background.unasked.as_deref()
        {
            return false;
        }
        self.background.unasked = None;
        if self.busy() {
            self.background.unasked_ended = Some(turn.clone());
        }
        self.background_changed(step);
        true
    }

    /// The turn Codex took the prompt into, `turn`, when it had ended before
    /// Codex said so.
    pub(super) fn taken_into_ended(&mut self, turn: &Value) -> Option<Value> {
        self.background
            .unasked_ended
            .take()
            .filter(|ended| ended["id"] == turn["id"])
    }

    /// Codex took a prompt, perhaps into the turn it ran on its own.
    pub(super) fn asked(&mut self, step: &mut Step) {
        if self.background.unasked.take().is_some() {
            self.background_changed(step);
        }
    }

    /// The app server ended. The commands it left may run on, and no other
    /// app server lists them.
    pub(super) fn lose_background(&mut self, in_turn: bool, step: &mut Step) {
        let nothing_ran = self.background.told.as_ref().is_some_and(Vec::is_empty)
            && self.background.reading.is_none()
            && !in_turn;
        if !nothing_ran {
            self.tell_background(None, step);
        }
        self.background.reading = None;
        self.release(step);
    }
}
