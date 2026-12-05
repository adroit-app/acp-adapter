use super::*;
use crate::adapter::agent::{AgentCommand, AgentEvent, Answer, AskId, Question};
use agent_client_protocol::v1::schema::{
    ContentBlock, ContentChunk, PermissionOption, PermissionOptionKind, SessionId, SessionUpdate,
    StopReason, SubagentUpdate, ToolCall, ToolCallUpdate, ToolCallUpdateFields,
};
use pretty_assertions::assert_eq;

fn session() -> Session {
    Session::new(SessionId::new("s"), ClientView { subagents: true })
}

fn text(text: &str) -> Vec<ContentBlock> {
    vec![ContentBlock::from(text.to_string())]
}

fn submit(prompt: &str) -> Submit {
    Submit {
        prompt: text(prompt),
        key: None,
        steer: false,
    }
}

fn keyed(prompt: &str, key: &str) -> Submit {
    Submit {
        key: Some(key.into()),
        ..submit(prompt)
    }
}

/// The prompts the effects send the agent, by their text.
fn sent(effects: &[Effect]) -> Vec<(PromptId, String)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Agent(AgentCommand::Prompt { id, prompt }) => match &prompt[0] {
                ContentBlock::Text(text) => Some((id.clone(), text.text.clone())),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn responses(effects: &[Effect]) -> Vec<(u64, Outcome)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Respond { request, outcome } => Some((request.0, outcome.clone())),
            _ => None,
        })
        .collect()
}

fn commands(effects: &[Effect]) -> Vec<AgentCommand> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Agent(command) => Some(command.clone()),
            _ => None,
        })
        .collect()
}

fn ended() -> AgentEvent {
    AgentEvent::TurnEnded {
        stop: StopReason::EndTurn,
    }
}

fn permission(rule: Option<&str>) -> Question {
    Question::Permission {
        session: SessionId::new("s"),
        tool_call: ToolCallUpdate::new("t1", ToolCallUpdateFields::new()),
        options: vec![
            PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
            PermissionOption::new("always", "Always allow", PermissionOptionKind::AllowAlways),
            PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
        ],
        rule: rule.map(str::to_string),
    }
}

#[test]
fn a_prompt_on_an_idle_session_goes_to_the_agent_at_once() {
    let mut session = session();
    let effects = session.prompt(RequestId(1), submit("hi"));
    assert_eq!(sent(&effects).len(), 1);
    assert_eq!(sent(&effects)[0].1, "hi");
    assert!(
        responses(&effects).is_empty(),
        "answered when its turn ends"
    );
}

#[test]
fn a_prompt_is_answered_with_the_stop_reason_of_its_turn() {
    let mut session = session();
    let first = session.prompt(RequestId(1), submit("hi"));
    let (id, _) = sent(&first)[0].clone();
    session.agent(AgentEvent::Taken { id });
    let effects = session.agent(AgentEvent::TurnEnded {
        stop: StopReason::MaxTokens,
    });
    assert_eq!(
        responses(&effects),
        [(1, Outcome::Stopped(StopReason::MaxTokens))]
    );
}

#[test]
fn a_prompt_sent_while_a_turn_runs_is_held_until_the_turn_ends() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    let held = session.prompt(RequestId(2), submit("second"));
    assert!(
        sent(&held).is_empty(),
        "the agent gets one prompt at a time"
    );
    assert!(held.contains(&Effect::QueueChanged));
    assert_eq!(session.held().len(), 1);

    let effects = session.agent(ended());
    assert_eq!(
        responses(&effects),
        [(1, Outcome::Stopped(StopReason::EndTurn))]
    );
    assert_eq!(sent(&effects)[0].1, "second");
    assert!(session.held().is_empty());
}

#[test]
fn held_prompts_go_to_the_agent_in_the_order_they_came() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    session.prompt(RequestId(2), submit("second"));
    session.prompt(RequestId(3), submit("third"));
    let texts: Vec<String> = session
        .held()
        .into_iter()
        .map(|held| held_text(&held))
        .collect();
    assert_eq!(texts, ["second", "third"]);
    assert_eq!(sent(&session.agent(ended()))[0].1, "second");
    assert_eq!(sent(&session.agent(ended()))[0].1, "third");
}

fn held_text(held: &Held) -> String {
    match &held.prompt[0] {
        ContentBlock::Text(text) => text.text.clone(),
        _ => String::new(),
    }
}

#[test]
fn a_held_prompt_can_be_withdrawn_and_its_request_is_answered_cancelled() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    session.prompt(RequestId(2), submit("second"));
    let id = session.held()[0].id.clone();
    let effects = session.withdraw(&id).expect("it was held");
    assert_eq!(
        responses(&effects),
        [(2, Outcome::Stopped(StopReason::Cancelled))]
    );
    assert!(effects.contains(&Effect::QueueChanged));
    assert!(session.held().is_empty());
    assert!(sent(&session.agent(ended())).is_empty());
}

#[test]
fn a_prompt_the_agent_has_already_been_sent_cannot_be_withdrawn() {
    let mut session = session();
    let effects = session.prompt(RequestId(1), submit("first"));
    let (id, _) = sent(&effects)[0].clone();
    assert!(session.withdraw(&id).is_none());
}

#[test]
fn cancel_interrupts_the_turn_and_answers_it_cancelled() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    let effects = session.cancel();
    assert_eq!(commands(&effects), [AgentCommand::Interrupt]);
    let effects = session.agent(ended());
    assert_eq!(
        responses(&effects),
        [(1, Outcome::Stopped(StopReason::Cancelled))],
        "a cancelled turn is cancelled whatever the agent says it stopped for"
    );
}

#[test]
fn cancel_drops_the_held_prompts_too() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    session.prompt(RequestId(2), submit("second"));
    let effects = session.cancel();
    assert_eq!(
        responses(&effects),
        [(2, Outcome::Stopped(StopReason::Cancelled))]
    );
    assert!(session.held().is_empty());
}

#[test]
fn cancel_on_an_idle_session_does_nothing() {
    let mut session = session();
    assert!(session.cancel().is_empty());
}

#[test]
fn a_steering_prompt_interrupts_the_turn_and_goes_next() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    session.prompt(RequestId(2), submit("queued"));
    let steer = session.prompt(
        RequestId(3),
        Submit {
            steer: true,
            ..submit("change of plan")
        },
    );
    assert_eq!(commands(&steer), [AgentCommand::Interrupt]);
    let effects = session.agent(ended());
    assert_eq!(
        responses(&effects),
        [(1, Outcome::Stopped(StopReason::Cancelled))]
    );
    assert_eq!(sent(&effects)[0].1, "change of plan");
    assert_eq!(held_text(&session.held()[0]), "queued");
}

#[test]
fn a_steering_prompt_on_an_idle_session_is_an_ordinary_prompt() {
    let mut session = session();
    let effects = session.prompt(
        RequestId(1),
        Submit {
            steer: true,
            ..submit("go")
        },
    );
    assert_eq!(sent(&effects)[0].1, "go");
    assert!(!commands(&effects).contains(&AgentCommand::Interrupt));
}

#[test]
fn a_resent_prompt_with_the_same_key_runs_once_and_both_requests_get_its_answer() {
    let mut session = session();
    let first = session.prompt(RequestId(1), keyed("migrate", "k1"));
    let again = session.prompt(RequestId(2), keyed("migrate", "k1"));
    assert_eq!(sent(&first).len(), 1);
    assert!(sent(&again).is_empty());
    let effects = session.agent(ended());
    assert_eq!(
        responses(&effects),
        [
            (1, Outcome::Stopped(StopReason::EndTurn)),
            (2, Outcome::Stopped(StopReason::EndTurn))
        ]
    );
}

#[test]
fn a_prompt_resent_after_its_turn_is_answered_without_running_again() {
    let mut session = session();
    session.prompt(RequestId(1), keyed("migrate", "k1"));
    session.agent(ended());
    let again = session.prompt(RequestId(2), keyed("migrate", "k1"));
    assert!(sent(&again).is_empty());
    assert_eq!(
        responses(&again),
        [(2, Outcome::Stopped(StopReason::EndTurn))]
    );
}

#[test]
fn a_resent_held_prompt_is_held_once() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    session.prompt(RequestId(2), keyed("second", "k2"));
    session.prompt(RequestId(3), keyed("second", "k2"));
    assert_eq!(session.held().len(), 1);
    let effects = session.agent(ended());
    assert_eq!(sent(&effects).len(), 1);
    let effects = session.agent(ended());
    assert_eq!(
        responses(&effects),
        [
            (2, Outcome::Stopped(StopReason::EndTurn)),
            (3, Outcome::Stopped(StopReason::EndTurn))
        ]
    );
}

#[test]
fn a_withdrawn_prompt_leaves_its_key_unused() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    session.prompt(RequestId(2), keyed("second", "k2"));
    let id = session.held()[0].id.clone();
    session.withdraw(&id);
    session.agent(ended());
    let again = session.prompt(RequestId(3), keyed("second", "k2"));
    assert_eq!(sent(&again).len(), 1, "a withdrawn prompt was never taken");
}

#[test]
fn the_same_key_names_the_same_prompt_id_so_a_history_recognises_it() {
    let mut one = session();
    let mut other = session();
    let a = sent(&one.prompt(RequestId(1), keyed("x", "k")))[0]
        .0
        .clone();
    let b = sent(&other.prompt(RequestId(1), keyed("x", "k")))[0]
        .0
        .clone();
    assert_eq!(a, b);
}

#[test]
fn a_keyed_prompt_whose_id_the_history_holds_is_not_run_again() {
    let mut first = session();
    let id = sent(&first.prompt(RequestId(1), keyed("x", "k")))[0]
        .0
        .clone();
    let mut reloaded = session();
    reloaded.remember([id]);
    let again = reloaded.prompt(RequestId(2), keyed("x", "k"));
    assert!(sent(&again).is_empty());
    assert_eq!(
        responses(&again),
        [(2, Outcome::Stopped(StopReason::EndTurn))]
    );
}

#[test]
fn a_key_out_of_bounds_is_rejected_and_nothing_runs() {
    let mut session = session();
    for key in [String::new(), "k".repeat(256)] {
        let effects = session.prompt(RequestId(1), keyed("x", &key));
        assert!(sent(&effects).is_empty());
        assert!(matches!(responses(&effects)[0].1, Outcome::Invalid(_)));
    }
}

#[test]
fn a_question_goes_to_the_client_and_its_answer_to_the_agent() {
    let mut session = session();
    session.prompt(RequestId(1), submit("go"));
    let ask = AskId("a1".into());
    let asked = session.agent(AgentEvent::Asked {
        ask: ask.clone(),
        question: permission(None),
    });
    assert!(matches!(&asked[..], [Effect::Ask { ask: a, .. }] if *a == ask));
    let answered = session.answered(
        ask.clone(),
        Answer::Selected {
            option: "allow".into(),
        },
    );
    assert_eq!(
        commands(&answered),
        [AgentCommand::Answer {
            ask,
            answer: Answer::Selected {
                option: "allow".into()
            }
        }]
    );
}

#[test]
fn an_answer_to_a_question_no_longer_open_is_dropped() {
    let mut session = session();
    assert!(
        session
            .answered(AskId("gone".into()), Answer::Cancelled)
            .is_empty()
    );
}

#[test]
fn cancel_closes_every_open_question() {
    let mut session = session();
    session.prompt(RequestId(1), submit("go"));
    session.agent(AgentEvent::Asked {
        ask: AskId("a1".into()),
        question: permission(None),
    });
    let effects = session.cancel();
    assert!(commands(&effects).contains(&AgentCommand::Answer {
        ask: AskId("a1".into()),
        answer: Answer::Cancelled
    }));
    assert!(
        session
            .answered(AskId("a1".into()), Answer::Cancelled)
            .is_empty()
    );
}

#[test]
fn an_always_answer_allows_the_same_rule_without_asking_again() {
    let mut session = session();
    session.prompt(RequestId(1), submit("go"));
    session.agent(AgentEvent::Asked {
        ask: AskId("a1".into()),
        question: permission(Some("Bash(ls)")),
    });
    session.answered(
        AskId("a1".into()),
        Answer::Selected {
            option: "always".into(),
        },
    );
    let again = session.agent(AgentEvent::Asked {
        ask: AskId("a2".into()),
        question: permission(Some("Bash(ls)")),
    });
    assert_eq!(
        again,
        [Effect::Agent(AgentCommand::Answer {
            ask: AskId("a2".into()),
            answer: Answer::Selected {
                option: "always".into()
            }
        })]
    );
    let other = session.agent(AgentEvent::Asked {
        ask: AskId("a3".into()),
        question: permission(Some("Bash(rm)")),
    });
    assert!(matches!(&other[..], [Effect::Ask { .. }]));
}

#[test]
fn an_agent_that_exits_mid_turn_fails_the_turn_and_takes_the_next_prompt() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    session.prompt(RequestId(2), submit("second"));
    session.agent(AgentEvent::Asked {
        ask: AskId("a1".into()),
        question: permission(None),
    });
    let effects = session.agent(AgentEvent::Exited);
    assert!(matches!(
        &responses(&effects)[..],
        [(1, Outcome::Failed(_))]
    ));
    assert_eq!(sent(&effects)[0].1, "second");
    assert!(
        session
            .answered(AskId("a1".into()), Answer::Cancelled)
            .is_empty(),
        "the question went with the process"
    );
}

#[test]
fn an_agent_that_exits_after_a_cancel_ends_the_turn_cancelled() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    session.cancel();
    let effects = session.agent(AgentEvent::Exited);
    assert_eq!(
        responses(&effects),
        [(1, Outcome::Stopped(StopReason::Cancelled))]
    );
}

#[test]
fn a_keyed_prompt_that_failed_before_the_agent_took_it_may_be_resent() {
    let mut session = session();
    session.prompt(RequestId(1), keyed("x", "k"));
    session.agent(AgentEvent::Exited);
    let again = session.prompt(RequestId(2), keyed("x", "k"));
    assert_eq!(sent(&again).len(), 1);
}

#[test]
fn a_keyed_prompt_the_agent_took_is_not_run_again_even_if_its_turn_failed() {
    let mut session = session();
    let id = sent(&session.prompt(RequestId(1), keyed("x", "k")))[0]
        .0
        .clone();
    session.agent(AgentEvent::Taken { id });
    session.agent(AgentEvent::Exited);
    let again = session.prompt(RequestId(2), keyed("x", "k"));
    assert!(sent(&again).is_empty());
    assert!(matches!(&responses(&again)[..], [(2, Outcome::Failed(_))]));
}

#[test]
fn a_failed_turn_fails_its_prompt() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    let effects = session.agent(AgentEvent::TurnFailed {
        error: "overloaded".into(),
    });
    assert_eq!(
        responses(&effects),
        [(1, Outcome::Failed("overloaded".into()))]
    );
}

#[test]
fn a_turn_end_with_no_turn_in_flight_is_ignored() {
    let mut session = session();
    assert!(session.agent(ended()).is_empty());
}

#[test]
fn updates_go_to_the_session_they_name() {
    let mut session = session();
    let update = SessionUpdate::AgentMessageChunk(ContentChunk::new("hi".into()));
    let effects = session.agent(AgentEvent::Update {
        session: SessionId::new("s"),
        update: update.clone(),
    });
    assert_eq!(
        effects,
        [Effect::Update {
            session: SessionId::new("s"),
            update
        }]
    );
}

#[test]
fn without_the_subagents_capability_a_subagent_s_tool_calls_show_on_the_session() {
    let mut session = Session::new(SessionId::new("s"), ClientView { subagents: false });
    let announce = session.agent(AgentEvent::Update {
        session: SessionId::new("s"),
        update: SessionUpdate::SubagentUpdate(SubagentUpdate::new("child")),
    });
    assert!(announce.is_empty(), "subagent_update needs the capability");
    let call = SessionUpdate::ToolCall(ToolCall::new("t2", "Read a.rs"));
    let effects = session.agent(AgentEvent::Update {
        session: SessionId::new("child"),
        update: call.clone(),
    });
    assert_eq!(
        effects,
        [Effect::Update {
            session: SessionId::new("s"),
            update: call
        }]
    );
    let text = session.agent(AgentEvent::Update {
        session: SessionId::new("child"),
        update: SessionUpdate::AgentMessageChunk(ContentChunk::new("hi".into())),
    });
    assert!(text.is_empty(), "a subagent's words are not the agent's");
}

#[test]
fn without_the_subagents_capability_a_subagent_s_question_is_asked_on_the_session() {
    let mut session = Session::new(SessionId::new("s"), ClientView { subagents: false });
    session.prompt(RequestId(1), submit("go"));
    let Question::Permission {
        tool_call, options, ..
    } = permission(None)
    else {
        unreachable!()
    };
    let effects = session.agent(AgentEvent::Asked {
        ask: AskId("a".into()),
        question: Question::Permission {
            session: SessionId::new("child"),
            tool_call,
            options,
            rule: None,
        },
    });
    assert!(
        matches!(&effects[..], [Effect::Ask { question, .. }] if question.session() == &SessionId::new("s"))
    );
}

fn signed_out() -> AgentEvent {
    AgentEvent::SignInRequired {
        error: "Not logged in".into(),
    }
}

#[test]
fn a_turn_that_needs_a_sign_in_is_answered_auth_required() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    let effects = session.agent(signed_out());
    assert_eq!(
        responses(&effects),
        [(1, Outcome::AuthRequired("Not logged in".into()))]
    );
}

#[test]
fn prompts_held_behind_a_turn_that_needs_a_sign_in_stay_held() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    session.prompt(RequestId(2), submit("second"));
    let effects = session.agent(signed_out());
    assert!(sent(&effects).is_empty(), "they would fail the same way");
    assert_eq!(session.held().len(), 1);
    assert!(!session.busy());
}

#[test]
fn the_next_prompt_after_a_sign_in_failure_sends_the_held_prompts_first() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    session.prompt(RequestId(2), submit("second"));
    session.agent(signed_out());
    let effects = session.prompt(RequestId(3), submit("third"));
    assert_eq!(sent(&effects)[0].1, "second");
    assert_eq!(held_text(&session.held()[0]), "third");
}

#[test]
fn a_keyed_prompt_that_needed_a_sign_in_runs_again_under_a_new_id_when_resent() {
    let mut session = session();
    let first = sent(&session.prompt(RequestId(1), keyed("x", "k")))[0]
        .0
        .clone();
    session.agent(AgentEvent::Taken { id: first.clone() });
    session.agent(signed_out());
    let again = sent(&session.prompt(RequestId(2), keyed("x", "k")));
    assert_eq!(again.len(), 1, "an error leaves the key unused");
    assert_ne!(
        again[0].0, first,
        "the agent may skip an id it has seen, so the resend gets its own"
    );
}

#[test]
fn cancel_after_a_sign_in_failure_drops_the_held_prompts() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    session.prompt(RequestId(2), submit("second"));
    session.agent(signed_out());
    let effects = session.cancel();
    assert_eq!(
        responses(&effects),
        [(2, Outcome::Stopped(StopReason::Cancelled))]
    );
    let next = session.prompt(RequestId(3), submit("third"));
    assert_eq!(sent(&next)[0].1, "third");
}
