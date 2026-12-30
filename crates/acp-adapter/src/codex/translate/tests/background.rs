use super::*;
use pretty_assertions::assert_eq;

const LIST: &str = "thread/backgroundTerminals/list";

fn note(method: &str, params: Value) -> Value {
    json!({ "method": method, "params": params })
}

fn command(method: &str, thread: &str, id: &str, status: &str) -> Value {
    note(
        method,
        json!({ "threadId": thread, "item": {
            "type": "commandExecution", "id": id, "command": "sleep 40", "status": status,
        } }),
    )
}

fn started(thread: &str, id: &str) -> Value {
    command("item/started", thread, id, "inProgress")
}

fn finished(thread: &str, id: &str) -> Value {
    command("item/completed", thread, id, "completed")
}

fn turn(method: &str, thread: &str, turn: &str) -> Value {
    note(
        method,
        json!({ "threadId": thread, "turn": { "id": turn, "status": "completed" } }),
    )
}

fn activity(kind: &str) -> Value {
    note(
        "item/completed",
        json!({ "threadId": "thr-1", "item": {
            "type": "subAgentActivity", "id": format!("act-{kind}"), "agentThreadId": "child", "kind": kind,
        } }),
    )
}

/// The background lists `step` tells, each as JSON; `null` for work that
/// cannot be accounted for.
fn told(step: &Step) -> Vec<Value> {
    step.events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Background { work } => Some(serde_json::to_value(work).unwrap()),
            _ => None,
        })
        .collect()
}

fn ends(step: &Step) -> bool {
    step.events
        .iter()
        .any(|event| matches!(event, AgentEvent::TurnEnded { .. }))
}

fn reads(step: &Step) -> bool {
    step.send.iter().any(|sent| sent["method"] == LIST)
}

/// Answers the read `step` sent with the commands `ids`.
fn lists(codex: &mut Codex, step: &Step, ids: &[&str]) -> Step {
    lists_page(codex, step, ids, None)
}

fn lists_page(codex: &mut Codex, step: &Step, ids: &[&str], next: Option<&str>) -> Step {
    let data: Vec<_> = ids
        .iter()
        .map(|id| json!({ "itemId": id, "processId": "7", "command": "sleep 40", "cwd": "/work" }))
        .collect();
    let id = sent_request(step, LIST)["id"].clone();
    codex.message(&json!({ "id": id, "result": { "data": data, "nextCursor": next } }))
}

fn refuses(codex: &mut Codex, step: &Step) -> Step {
    let id = sent_request(step, LIST)["id"].clone();
    codex.message(&json!({ "id": id, "error": { "code": -32600, "message": "unknown variant" } }))
}

/// A translation whose thread opened, with the step that opened it.
fn open() -> (Codex, Step) {
    let mut codex = Codex::new(start());
    codex.begin();
    codex.message(&json!({ "id": 1, "result": {} }));
    let step = codex.message(&json!({ "id": 2, "result": { "thread": { "id": "thr-1" } } }));
    (codex, step)
}

/// A translation Codex told it runs nothing, whose turn `t1` runs.
fn in_turn() -> Codex {
    let (mut codex, step) = open();
    lists(&mut codex, &step, &[]);
    begin(&mut codex, "p1", "t1");
    codex
}

fn begin(codex: &mut Codex, id: &str, turn: &str) {
    let step = prompt(codex, id, "go");
    let id = sent_request(&step, "turn/start")["id"].clone();
    codex.message(&json!({ "id": id, "result": { "turn": { "id": turn } } }));
}

fn end(codex: &mut Codex, id: &str) -> Step {
    codex.message(&turn("turn/completed", "thr-1", id))
}

/// A translation whose turn ended with the command `c1` still running.
fn left_running() -> Codex {
    let mut codex = in_turn();
    codex.message(&started("thr-1", "c1"));
    let step = end(&mut codex, "t1");
    lists(&mut codex, &step, &["c1"]);
    codex
}

fn call(id: &str) -> Value {
    json!({ "type": "tool_call", "toolCallId": id })
}

fn own_turn() -> Value {
    json!({ "type": "_acp-adapter/unreported-work", "reason": "native_running" })
}

fn child() -> Value {
    json!({ "type": "subagent", "sessionId": "child" })
}

#[test]
fn an_opened_thread_is_told_to_run_nothing_once_codex_says_so() {
    let (mut codex, step) = open();
    assert_eq!(sent_request(&step, LIST)["params"]["threadId"], "thr-1");
    assert_eq!(told(&step), Vec::<Value>::new());
    let step = lists(&mut codex, &step, &[]);
    assert_eq!(told(&step), [json!([])]);
}

#[test]
fn a_turn_ends_only_with_what_codex_still_runs_told() {
    let mut codex = in_turn();
    codex.message(&started("thr-1", "c1"));
    let step = end(&mut codex, "t1");
    assert!(
        !ends(&step),
        "the client would read the last list as current"
    );
    let step = lists(&mut codex, &step, &["c1"]);
    assert_eq!(told(&step), [json!([call("c1")])]);
    assert!(matches!(
        step.events.last(),
        Some(AgentEvent::TurnEnded {
            stop: StopReason::EndTurn
        })
    ));
}

#[test]
fn a_command_that_ends_after_its_turn_leaves_the_list() {
    let mut codex = left_running();
    let step = codex.message(&finished("thr-1", "c1"));
    let step = lists(&mut codex, &step, &[]);
    assert_eq!(told(&step), [json!([])]);
    assert!(!ends(&step));
}

#[test]
fn every_page_of_the_list_is_read_before_it_is_told() {
    let mut codex = in_turn();
    codex.message(&started("thr-1", "c1"));
    codex.message(&started("thr-1", "c2"));
    let step = end(&mut codex, "t1");
    let step = lists_page(&mut codex, &step, &["c1"], Some("more"));
    assert_eq!(told(&step), Vec::<Value>::new());
    assert_eq!(sent_request(&step, LIST)["params"]["cursor"], "more");
    let step = lists(&mut codex, &step, &["c2"]);
    assert_eq!(told(&step), [json!([call("c1"), call("c2")])]);
}

#[test]
fn pages_that_lead_nowhere_are_not_a_list() {
    let mut codex = in_turn();
    let step = end(&mut codex, "t1");
    let step = lists_page(&mut codex, &step, &[], Some("same"));
    let step = lists_page(&mut codex, &step, &[], Some("same"));
    assert_eq!(told(&step), [Value::Null]);
    assert!(ends(&step));
}

#[test]
fn a_command_the_session_was_not_told_of_is_listed_by_what_it_runs() {
    let mut codex = in_turn();
    let step = end(&mut codex, "t1");
    let step = lists(&mut codex, &step, &["unseen"]);
    assert_eq!(
        told(&step),
        [json!([{ "type": "_acp-adapter/task", "taskId": "unseen", "description": "sleep 40" }])]
    );
}

#[test]
fn a_codex_that_cannot_list_its_commands_ends_turns_at_once_and_tells_no_list() {
    let (mut codex, step) = open();
    assert_eq!(told(&refuses(&mut codex, &step)), Vec::<Value>::new());
    begin(&mut codex, "p1", "t1");
    let step = end(&mut codex, "t1");
    assert!(ends(&step));
    assert_eq!(told(&refuses(&mut codex, &step)), Vec::<Value>::new());
}

#[test]
fn a_read_that_fails_after_one_that_did_not_tells_the_work_unknown_and_ends_the_turn() {
    let mut codex = in_turn();
    let step = end(&mut codex, "t1");
    let step = refuses(&mut codex, &step);
    assert_eq!(told(&step), [Value::Null]);
    assert!(ends(&step));
    begin(&mut codex, "p2", "t2");
    let step = end(&mut codex, "t2");
    let step = lists(&mut codex, &step, &[]);
    assert_eq!(told(&step), [json!([])]);
}

#[test]
fn a_list_read_before_a_turn_began_says_nothing_of_that_turn() {
    let mut codex = left_running();
    let reading = codex.message(&finished("thr-1", "c1"));
    begin(&mut codex, "p2", "t2");
    codex.message(&started("thr-1", "foreground"));
    let step = lists(&mut codex, &reading, &["foreground"]);
    assert_eq!(told(&step), Vec::<Value>::new());
    let step = end(&mut codex, "t2");
    assert_eq!(told(&lists(&mut codex, &step, &[])), [json!([])]);
}

#[test]
fn a_list_read_before_a_command_ended_is_read_again() {
    let mut codex = in_turn();
    codex.message(&started("thr-1", "c1"));
    let first = end(&mut codex, "t1");
    let second = codex.message(&finished("thr-1", "c1"));
    let step = lists(&mut codex, &first, &["c1"]);
    assert_eq!(told(&step), Vec::<Value>::new());
    assert!(!ends(&step));
    let step = lists(&mut codex, &second, &[]);
    assert!(ends(&step));
}

#[test]
fn a_command_left_running_that_ends_during_the_next_turn_leaves_the_list_at_once() {
    let mut codex = left_running();
    begin(&mut codex, "p2", "t2");
    let step = codex.message(&finished("thr-1", "c1"));
    assert_eq!(told(&step), [json!([])]);
    assert!(!reads(&step), "the list would hold the turn's own commands");
}

#[test]
fn a_prompt_handed_over_while_a_turn_s_end_waits_on_the_list_runs_next() {
    let mut codex = in_turn();
    let reading = end(&mut codex, "t1");
    let step = prompt(&mut codex, "p2", "more");
    assert_eq!(step.send, Vec::<Value>::new());
    let step = lists(&mut codex, &reading, &[]);
    assert!(ends(&step));
    assert_eq!(
        sent_request(&step, "turn/start")["params"]["clientUserMessageId"],
        "p2"
    );
}

#[test]
fn a_subagent_at_work_after_the_turn_is_listed_until_its_turn_ends() {
    let mut codex = in_turn();
    codex.message(&activity("started"));
    codex.message(&turn("turn/started", "child", "ct"));
    codex.message(&started("child", "cc"));
    let step = end(&mut codex, "t1");
    let step = lists(&mut codex, &step, &[]);
    assert_eq!(told(&step), [json!([child()])]);

    codex.message(&finished("child", "cc"));
    let step = codex.message(&turn("turn/completed", "child", "ct"));
    assert_eq!(told(&lists(&mut codex, &step, &[])), [json!([])]);
}

#[test]
fn a_command_a_finished_subagent_left_running_keeps_the_subagent_listed() {
    let mut codex = in_turn();
    codex.message(&activity("started"));
    codex.message(&turn("turn/started", "child", "ct"));
    codex.message(&started("child", "cc"));
    codex.message(&turn("turn/completed", "child", "ct"));
    codex.message(&activity("completed"));
    let step = end(&mut codex, "t1");
    let step = lists(&mut codex, &step, &[]);
    assert_eq!(sent_request(&step, LIST)["params"]["threadId"], "child");
    assert!(!ends(&step));
    let step = lists(&mut codex, &step, &["cc"]);
    assert_eq!(told(&step), [json!([child()])]);

    let step = codex.message(&finished("child", "cc"));
    assert_eq!(told(&lists(&mut codex, &step, &[])), [json!([])]);
}

#[test]
fn a_subagent_whose_commands_cannot_be_listed_is_taken_to_run_the_one_it_left() {
    let mut codex = in_turn();
    codex.message(&activity("started"));
    codex.message(&started("child", "cc"));
    codex.message(&turn("turn/completed", "child", "ct"));
    let step = end(&mut codex, "t1");
    let step = lists(&mut codex, &step, &[]);
    let step = refuses(&mut codex, &step);
    assert_eq!(told(&step), [json!([child()])]);
}

#[test]
fn a_message_left_for_a_finished_subagent_is_not_work() {
    let mut codex = in_turn();
    codex.message(&activity("started"));
    codex.message(&turn("turn/started", "child", "ct"));
    codex.message(&turn("turn/completed", "child", "ct"));
    codex.message(&activity("interacted"));
    let step = end(&mut codex, "t1");
    let step = lists(&mut codex, &step, &[]);
    assert_eq!(told(&step), Vec::<Value>::new(), "still the empty list");
    assert!(ends(&step));
}

#[test]
fn a_subagent_the_history_left_running_is_not_at_work() {
    let mut codex = Codex::new(Start {
        thread: Some("thr-1".into()),
        replay: true,
        ..start()
    });
    codex.begin();
    codex.message(&json!({ "id": 1, "result": {} }));
    codex.message(&json!({ "id": 2, "result": { "thread": { "id": "thr-1" } } }));
    let step = codex.message(&json!({ "id": 3, "result": { "data": [{
        "turnId": "old", "startedAtMs": 1, "completedAtMs": 2, "item": activity("started")["params"]["item"],
    }] } }));
    assert!(step.opened.is_some());
    assert_eq!(told(&lists(&mut codex, &step, &[])), [json!([])]);
}

#[test]
fn a_turn_codex_runs_on_its_own_is_unreported_work_a_cancel_interrupts() {
    let (mut codex, step) = open();
    lists(&mut codex, &step, &[]);
    let step = codex.message(&turn("turn/started", "thr-1", "own"));
    assert_eq!(
        told(&step),
        [json!([own_turn()])],
        "before the list is read"
    );
    let step = lists(&mut codex, &step, &[]);
    assert_eq!(told(&step), Vec::<Value>::new());
    let step = codex.command(AgentCommand::Interrupt);
    assert_eq!(
        sent_request(&step, "turn/interrupt")["params"]["turnId"],
        "own"
    );
    let step = end(&mut codex, "own");
    assert_eq!(told(&lists(&mut codex, &step, &[])), [json!([])]);
}

#[test]
fn a_turn_codex_runs_on_its_own_is_told_beside_the_command_left_running() {
    let mut codex = left_running();
    let step = codex.message(&turn("turn/started", "thr-1", "own"));
    assert_eq!(told(&step), [json!([call("c1"), own_turn()])]);
}

#[test]
fn a_turn_codex_runs_on_its_own_stays_told_when_the_list_cannot_be_read() {
    let (mut codex, step) = open();
    lists(&mut codex, &step, &[]);
    let step = codex.message(&turn("turn/started", "thr-1", "own"));
    assert_eq!(told(&step), [json!([own_turn()])]);
    assert_eq!(told(&refuses(&mut codex, &step)), Vec::<Value>::new());
    let step = end(&mut codex, "own");
    assert_eq!(told(&refuses(&mut codex, &step)), [Value::Null]);
}

#[test]
fn a_codex_that_cannot_list_its_commands_tells_nothing_of_a_turn_of_its_own() {
    let (mut codex, step) = open();
    refuses(&mut codex, &step);
    let step = codex.message(&turn("turn/started", "thr-1", "own"));
    assert_eq!(told(&step), Vec::<Value>::new());
    assert_eq!(told(&refuses(&mut codex, &step)), Vec::<Value>::new());
}

#[test]
fn an_app_server_that_ends_loses_sight_of_the_command_it_left_running() {
    assert_eq!(told(&left_running().exited()), [Value::Null]);
    let (mut codex, step) = open();
    lists(&mut codex, &step, &[]);
    assert_eq!(told(&codex.exited()), Vec::<Value>::new());
}

#[test]
fn a_turn_that_ended_before_the_app_server_did_keeps_its_end() {
    let mut codex = in_turn();
    end(&mut codex, "t1");
    let step = codex.exited();
    assert!(ends(&step));
    assert_eq!(told(&step), [Value::Null]);
    assert_eq!(step.events.last(), Some(&AgentEvent::Exited));
}

#[test]
fn a_turn_codex_refuses_to_start_leaves_the_list_to_be_read() {
    let (mut codex, opening) = open();
    let step = prompt(&mut codex, "p1", "go");
    lists(&mut codex, &opening, &[]);
    let id = sent_request(&step, "turn/start")["id"].clone();
    let step = codex.message(&json!({ "id": id, "error": { "message": "no" } }));
    assert_eq!(told(&lists(&mut codex, &step, &[])), [json!([])]);
}

fn collab(tool: &str, status: &str) -> Value {
    note(
        "item/completed",
        json!({ "threadId": "thr-1", "item": {
            "type": "collabAgentToolCall", "id": format!("collab-{tool}"), "tool": tool, "status": "completed",
            "receiverThreadIds": ["child"], "agentsStates": { "child": { "status": status } },
        } }),
    )
}

/// What is told once the turn `t1` ended with Codex listing no command.
fn told_at_the_end(codex: &mut Codex) -> Vec<Value> {
    let step = end(codex, "t1");
    told(&lists(codex, &step, &[]))
}

#[test]
fn a_subagent_a_collaboration_call_spawned_is_at_work_until_its_turn_ends() {
    let mut codex = in_turn();
    codex.message(&collab("spawnAgent", "pendingInit"));
    assert_eq!(told_at_the_end(&mut codex), [json!([child()])]);
    let step = codex.message(&turn("turn/completed", "child", "ct"));
    assert_eq!(told(&lists(&mut codex, &step, &[])), [json!([])]);
}

#[test]
fn a_status_a_collaboration_call_read_before_it_acted_is_not_what_the_subagent_does_now() {
    for (tool, status) in [("closeAgent", "running"), ("resumeAgent", "pendingInit")] {
        let mut codex = in_turn();
        codex.message(&collab("spawnAgent", "running"));
        codex.message(&turn("turn/completed", "child", "ct"));
        codex.message(&collab(tool, status));
        let step = end(&mut codex, "t1");
        let step = lists(&mut codex, &step, &[]);
        assert_eq!(told(&step), Vec::<Value>::new(), "{tool}");
    }
    for late in [collab("sendInput", "completed"), activity("completed")] {
        let mut codex = in_turn();
        codex.message(&collab("spawnAgent", "running"));
        codex.message(&turn("turn/completed", "child", "ct1"));
        codex.message(&turn("turn/started", "child", "ct2"));
        codex.message(&late);
        assert_eq!(told_at_the_end(&mut codex), [json!([child()])], "{late}");
    }
}

#[test]
fn a_subagent_codex_failed_to_close_is_still_at_work() {
    let mut codex = in_turn();
    codex.message(&collab("spawnAgent", "running"));
    codex.message(&collab("closeAgent", "running"));
    assert_eq!(told_at_the_end(&mut codex), [json!([child()])]);
}

#[test]
fn a_cancel_while_a_turn_s_end_waits_interrupts_the_turn_codex_started_since() {
    let mut codex = in_turn();
    end(&mut codex, "t1");
    codex.message(&turn("turn/started", "thr-1", "own"));
    let step = codex.command(AgentCommand::Interrupt);
    assert_eq!(
        sent_request(&step, "turn/interrupt")["params"]["turnId"],
        "own"
    );
}

#[test]
fn a_subagent_whose_thread_is_gone_runs_no_command() {
    let mut codex = in_turn();
    codex.message(&activity("started"));
    codex.message(&started("child", "cc"));
    codex.message(&turn("turn/completed", "child", "ct"));
    let step = end(&mut codex, "t1");
    let step = lists(&mut codex, &step, &[]);
    let id = sent_request(&step, LIST)["id"].clone();
    let step = codex.message(
        &json!({ "id": id, "error": { "code": -32600, "message": "thread not found: child" } }),
    );
    assert_eq!(told(&step), Vec::<Value>::new(), "still the empty list");
    assert!(ends(&step));
}

#[test]
fn a_subagent_left_at_work_stays_listed_during_the_next_turn_until_it_ends() {
    let mut codex = in_turn();
    codex.message(&activity("started"));
    assert_eq!(told_at_the_end(&mut codex), [json!([child()])]);
    begin(&mut codex, "p2", "t2");
    let step = codex.message(&finished("child", "cc"));
    assert_eq!(told(&step), Vec::<Value>::new());
    let step = codex.message(&turn("turn/completed", "child", "ct"));
    assert_eq!(told(&step), [json!([])]);
}

/// A translation whose Codex runs the turn `own` by itself while the prompt
/// `p1`, sent as the request returned, waits for its answer.
fn prompted_during_its_own() -> (Codex, Value) {
    let (mut codex, step) = open();
    lists(&mut codex, &step, &[]);
    codex.message(&turn("turn/started", "thr-1", "own"));
    let step = prompt(&mut codex, "p1", "go");
    let id = sent_request(&step, "turn/start")["id"].clone();
    (codex, id)
}

#[test]
fn a_turn_of_codex_s_own_leaves_the_list_once_it_ends_or_takes_the_prompt() {
    let (mut codex, _) = prompted_during_its_own();
    assert_eq!(told(&end(&mut codex, "own")), [json!([])]);

    let (mut codex, id) = prompted_during_its_own();
    let answer = json!({ "id": id, "result": { "turn": { "id": "own" } } });
    assert_eq!(told(&codex.message(&answer)), [json!([])]);
}

#[test]
fn a_turn_of_codex_s_own_never_leaves_an_empty_list_that_could_not_be_read() {
    let mut codex = left_running();
    let step = codex.message(&turn("turn/started", "thr-1", "own"));
    assert_eq!(told(&refuses(&mut codex, &step)), [json!([own_turn()])]);
    prompt(&mut codex, "p2", "go");
    assert_eq!(told(&end(&mut codex, "own")), Vec::<Value>::new());
}

#[test]
fn a_prompt_codex_took_into_its_own_turn_ends_with_that_turn() {
    let (mut codex, id) = prompted_during_its_own();
    let answer = json!({ "id": id, "result": { "turn": { "id": "own" } } });
    codex.message(&answer);
    let step = end(&mut codex, "own");
    assert!(ends(&lists(&mut codex, &step, &[])));

    let (mut codex, _) = prompted_during_its_own();
    end(&mut codex, "own");
    let step = codex.message(&answer);
    assert_eq!(step.events, [taken("p1")]);
    assert!(ends(&lists(&mut codex, &step, &[])));
}

#[test]
fn a_prompt_codex_runs_after_its_own_turn_does_not_end_with_that_turn() {
    let (mut codex, id) = prompted_during_its_own();
    end(&mut codex, "own");
    let step = codex.message(&json!({ "id": id, "result": { "turn": { "id": "t1" } } }));
    assert!(!reads(&step));
    let step = end(&mut codex, "t1");
    assert!(ends(&lists(&mut codex, &step, &[])));
}

#[test]
fn a_prompt_codex_refuses_fails_only_with_what_codex_runs_told() {
    let (mut codex, id) = prompted_during_its_own();
    let step = codex.message(&json!({ "id": id, "error": { "message": "no" } }));
    assert_eq!(step.events, []);
    let step = lists(&mut codex, &step, &[]);
    assert_eq!(told(&step), Vec::<Value>::new(), "its turn was told before");
    assert_eq!(
        step.events.last(),
        Some(&AgentEvent::TurnFailed { error: "no".into() })
    );
    let step = prompt(&mut codex, "p2", "again");
    assert_eq!(
        sent_request(&step, "turn/start")["params"]["clientUserMessageId"],
        "p2"
    );
}

#[test]
fn a_turn_codex_starts_while_the_last_one_s_end_waits_is_not_the_session_s() {
    let mut codex = in_turn();
    end(&mut codex, "t1");
    let step = codex.message(&turn("turn/started", "thr-1", "own"));
    assert_eq!(told(&step), [json!([own_turn()])]);
    assert!(!ends(&step));
    assert!(ends(&lists(&mut codex, &step, &[])));
}

#[test]
fn an_interrupt_while_a_turn_s_end_waits_does_not_stop_the_next_turn() {
    let mut codex = in_turn();
    let reading = end(&mut codex, "t1");
    assert_eq!(
        codex.command(AgentCommand::Interrupt).send,
        Vec::<Value>::new()
    );
    assert!(ends(&lists(&mut codex, &reading, &[])));
    let step = prompt(&mut codex, "p2", "go");
    let id = sent_request(&step, "turn/start")["id"].clone();
    let step = codex.message(&json!({ "id": id, "result": { "turn": { "id": "t2" } } }));
    assert_eq!(step.send, Vec::<Value>::new());
}

#[test]
fn an_app_server_that_ends_during_a_turn_loses_sight_of_what_the_turn_ran() {
    assert_eq!(told(&in_turn().exited()), [Value::Null]);
}
