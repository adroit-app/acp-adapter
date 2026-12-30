use super::*;
use crate::adapter::agent::{AgentCommand, AgentEvent, Answer, AskId, Doing, Question};
use agent_client_protocol::v1::schema::{
    ConfigOptionUpdate, ContentBlock, ContentChunk, PermissionOption, PermissionOptionKind,
    SessionConfigOption, SessionConfigOptionValue, SessionConfigSelectOption, SessionId,
    SessionUpdate, StopReason, SubagentUpdate, ToolCall, ToolCallUpdate, ToolCallUpdateFields,
};
use pretty_assertions::assert_eq;

fn session() -> Session {
    Session::new(
        SessionId::new("s"),
        ClientView {
            subagents: true,
            ..ClientView::default()
        },
    )
}

fn text(text: &str) -> Vec<ContentBlock> {
    vec![ContentBlock::from(text.to_string())]
}

fn submit(prompt: &str) -> Submit {
    Submit {
        prompt: text(prompt),
        key: None,
        delivery: Delivery::Later,
        context: Vec::new(),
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
            Effect::Agent(AgentCommand::Prompt { id, prompt, .. }) => match &prompt[0] {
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

fn removals(effects: &[Effect]) -> Vec<(u64, bool)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Removed { request, removed } => Some((request.0, *removed)),
            _ => None,
        })
        .collect()
}

fn redeliveries(effects: &[Effect]) -> Vec<(u64, Redelivery)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Redelivered {
                request,
                redelivery,
            } => Some((request.0, *redelivery)),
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
fn a_held_prompt_can_be_removed_and_its_request_is_answered_cancelled() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    session.prompt(RequestId(2), submit("second"));
    let id = session.held()[0].id.clone();
    let effects = session.remove(RequestId(9), &id);
    assert_eq!(removals(&effects), [(9, true)]);
    assert_eq!(
        responses(&effects),
        [(2, Outcome::Stopped(StopReason::Cancelled))]
    );
    assert!(effects.contains(&Effect::QueueChanged));
    assert!(session.held().is_empty());
    assert!(sent(&session.agent(ended())).is_empty());
}

#[test]
fn a_prompt_whose_turn_runs_cannot_be_removed() {
    let mut session = session();
    let effects = session.prompt(RequestId(1), submit("first"));
    let (id, _) = sent(&effects)[0].clone();
    let effects = session.remove(RequestId(9), &id);
    assert_eq!(removals(&effects), [(9, false)]);
    assert!(responses(&effects).is_empty());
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
fn a_removed_prompt_leaves_its_key_unused() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    session.prompt(RequestId(2), keyed("second", "k2"));
    let id = session.held()[0].id.clone();
    session.remove(RequestId(9), &id);
    session.agent(ended());
    let again = session.prompt(RequestId(3), keyed("second", "k2"));
    assert_eq!(sent(&again).len(), 1, "a removed prompt was never taken");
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

fn withdrawn(effects: &[Effect]) -> Vec<AskId> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Withdraw { ask } => Some(ask.clone()),
            _ => None,
        })
        .collect()
}

/// A session whose turn runs with questions `a1` and `a2` open.
fn asking() -> Session {
    let mut session = session();
    session.prompt(RequestId(1), submit("go"));
    for ask in ["a1", "a2"] {
        session.agent(AgentEvent::Asked {
            ask: AskId(ask.into()),
            question: permission(None),
        });
    }
    session
}

#[test]
fn cancel_withdraws_every_open_question_from_the_client() {
    let mut session = asking();
    let effects = session.cancel();
    assert_eq!(
        withdrawn(&effects),
        [AskId("a1".into()), AskId("a2".into())]
    );
}

#[test]
fn a_turn_that_ends_withdraws_the_questions_still_open() {
    let mut session = asking();
    let effects = session.agent(ended());
    assert_eq!(
        withdrawn(&effects),
        [AskId("a1".into()), AskId("a2".into())]
    );
}

#[test]
fn an_agent_that_exits_withdraws_the_questions_it_asked() {
    let mut session = asking();
    let effects = session.agent(AgentEvent::Exited);
    assert_eq!(
        withdrawn(&effects),
        [AskId("a1".into()), AskId("a2".into())]
    );
}

#[test]
fn a_question_the_agent_stops_waiting_on_is_withdrawn_and_not_answered() {
    let mut session = asking();
    let effects = session.agent(AgentEvent::Withdrawn {
        ask: AskId("a1".into()),
    });
    assert_eq!(
        effects,
        [Effect::Withdraw {
            ask: AskId("a1".into())
        }]
    );
    assert!(
        session
            .answered(AskId("a1".into()), Answer::Cancelled)
            .is_empty(),
        "nothing waits on its answer"
    );
}

#[test]
fn a_question_withdrawn_twice_is_withdrawn_once() {
    let mut session = asking();
    session.agent(AgentEvent::Withdrawn {
        ask: AskId("a1".into()),
    });
    assert!(
        session
            .agent(AgentEvent::Withdrawn {
                ask: AskId("a1".into())
            })
            .is_empty()
    );
}

#[test]
fn a_question_the_client_answered_is_not_withdrawn() {
    let mut session = asking();
    session.answered(
        AskId("a1".into()),
        Answer::Selected {
            option: "allow".into(),
        },
    );
    let effects = session.cancel();
    assert_eq!(withdrawn(&effects), [AskId("a2".into())]);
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
    let mut session = Session::new(
        SessionId::new("s"),
        ClientView {
            subagents: false,
            ..ClientView::default()
        },
    );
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
    let mut session = Session::new(
        SessionId::new("s"),
        ClientView {
            subagents: false,
            ..ClientView::default()
        },
    );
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

// ACP v2: a prompt is answered when the agent takes it, a prompt dropped
// before that is a cancelled request, and the session tells its foreground
// state.

fn v2() -> Session {
    Session::new(
        SessionId::new("s"),
        ClientView {
            subagents: true,
            compaction: true,
            protocol: Protocol::V2,
            ..ClientView::default()
        },
    )
}

fn states(effects: &[Effect]) -> Vec<Activity> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::State(activity) => Some(activity.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn v2_a_prompt_is_answered_when_the_agent_takes_it_with_its_message_id() {
    let mut session = v2();
    let sent_now = session.prompt(RequestId(1), submit("hi"));
    assert!(responses(&sent_now).is_empty());
    assert_eq!(states(&sent_now), [Activity::Running]);
    let (id, _) = sent(&sent_now)[0].clone();
    let taken = session.agent(AgentEvent::Taken { id: id.clone() });
    assert_eq!(responses(&taken), [(1, Outcome::Inserted(id.clone()))]);
    assert!(taken.contains(&Effect::Inserted {
        id,
        prompt: text("hi")
    }));
}

#[test]
fn v2_the_end_of_a_turn_is_told_as_idle_with_its_stop_reason() {
    let mut session = v2();
    let (id, _) = sent(&session.prompt(RequestId(1), submit("hi")))[0].clone();
    session.agent(AgentEvent::Taken { id });
    let ended = session.agent(AgentEvent::TurnEnded {
        stop: StopReason::MaxTokens,
    });
    assert!(responses(&ended).is_empty(), "answered when taken");
    assert_eq!(
        states(&ended),
        [Activity::Idle(Ending::Stopped(StopReason::MaxTokens))]
    );
}

#[test]
fn v2_a_held_prompt_runs_after_idle_and_is_answered_when_taken() {
    let mut session = v2();
    let (first, _) = sent(&session.prompt(RequestId(1), submit("first")))[0].clone();
    session.agent(AgentEvent::Taken { id: first });
    let held = session.prompt(RequestId(2), submit("second"));
    assert!(responses(&held).is_empty(), "held until inserted");
    let ended = session.agent(ended());
    assert_eq!(
        states(&ended),
        [
            Activity::Idle(Ending::Stopped(StopReason::EndTurn)),
            Activity::Running
        ]
    );
    let (second, _) = sent(&ended)[0].clone();
    let taken = session.agent(AgentEvent::Taken { id: second.clone() });
    assert_eq!(responses(&taken), [(2, Outcome::Inserted(second))]);
}

#[test]
fn v2_cancel_answers_held_prompts_as_dropped_and_ends_the_turn_cancelled() {
    let mut session = v2();
    let (first, _) = sent(&session.prompt(RequestId(1), submit("first")))[0].clone();
    session.agent(AgentEvent::Taken { id: first });
    session.prompt(RequestId(2), submit("second"));
    let cancelled = session.cancel();
    assert_eq!(responses(&cancelled), [(2, Outcome::Dropped)]);
    let ended = session.agent(ended());
    assert_eq!(
        states(&ended),
        [Activity::Idle(Ending::Stopped(StopReason::Cancelled))]
    );
}

#[test]
fn v2_a_resent_key_is_answered_with_the_message_id_it_was_taken_as() {
    let mut session = v2();
    let (id, _) = sent(&session.prompt(RequestId(1), keyed("x", "k")))[0].clone();
    session.agent(AgentEvent::Taken { id: id.clone() });
    let again = session.prompt(RequestId(2), keyed("x", "k"));
    assert!(sent(&again).is_empty());
    assert_eq!(responses(&again), [(2, Outcome::Inserted(id))]);
}

#[test]
fn v2_a_question_puts_the_turn_in_requires_action_until_answered() {
    let mut session = v2();
    let (id, _) = sent(&session.prompt(RequestId(1), submit("go")))[0].clone();
    session.agent(AgentEvent::Taken { id });
    let asked = session.agent(AgentEvent::Asked {
        ask: AskId("a1".into()),
        question: permission(None),
    });
    assert_eq!(states(&asked), [Activity::RequiresAction]);
    let answered = session.answered(
        AskId("a1".into()),
        Answer::Selected {
            option: "allow".into(),
        },
    );
    assert_eq!(states(&answered), [Activity::Running]);
}

#[test]
fn v2_the_last_question_withdrawn_puts_the_turn_back_to_running() {
    let mut session = v2();
    let (id, _) = sent(&session.prompt(RequestId(1), submit("go")))[0].clone();
    session.agent(AgentEvent::Taken { id });
    session.agent(AgentEvent::Asked {
        ask: AskId("a1".into()),
        question: permission(None),
    });
    let withdrawn = session.agent(AgentEvent::Withdrawn {
        ask: AskId("a1".into()),
    });
    assert_eq!(states(&withdrawn), [Activity::Running]);
}

#[test]
fn v2_close_withdraws_the_open_questions() {
    let mut session = v2();
    session.prompt(RequestId(1), submit("go"));
    session.agent(AgentEvent::Asked {
        ask: AskId("a1".into()),
        question: permission(None),
    });
    assert_eq!(withdrawn(&session.close()), [AskId("a1".into())]);
}

#[test]
fn v2_a_turn_that_fails_before_it_is_taken_fails_its_request_and_goes_idle() {
    let mut session = v2();
    session.prompt(RequestId(1), submit("first"));
    let failed = session.agent(AgentEvent::TurnFailed {
        error: "could not start".into(),
    });
    assert_eq!(
        responses(&failed),
        [(1, Outcome::Failed("could not start".into()))]
    );
    assert_eq!(
        states(&failed),
        [Activity::Idle(Ending::Failed("could not start".into()))]
    );
}

#[test]
fn v2_close_drops_what_is_held_and_ends_the_turn_at_once() {
    let mut session = v2();
    session.prompt(RequestId(1), submit("first"));
    session.prompt(RequestId(2), submit("second"));
    let closed = session.close();
    assert_eq!(
        responses(&closed),
        [(2, Outcome::Dropped), (1, Outcome::Dropped)]
    );
    assert!(commands(&closed).contains(&AgentCommand::Interrupt));
    assert_eq!(
        states(&closed),
        [Activity::Idle(Ending::Stopped(StopReason::Cancelled))]
    );
    assert!(!session.busy());
}

#[test]
fn v1_tells_no_foreground_state() {
    let mut session = session();
    let effects = session.prompt(RequestId(1), submit("hi"));
    assert!(states(&effects).is_empty());
}

/// The titles the effects tell the client.
fn titles(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Update {
                update: SessionUpdate::SessionInfoUpdate(info),
                ..
            } => match &info.title {
                agent_client_protocol::schema::MaybeUndefined::Value(title) => Some(title.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn taken(session: &mut Session, prompt: &str) -> Vec<Effect> {
    let effects = session.prompt(RequestId(0), submit(prompt));
    let (id, _) = sent(&effects).remove(0);
    let mut effects = session.agent(AgentEvent::Taken { id });
    effects.extend(session.agent(AgentEvent::TurnEnded {
        stop: StopReason::EndTurn,
    }));
    effects
}

#[test]
fn the_first_prompt_taken_titles_the_session_by_its_first_line() {
    let mut session = session();
    let effects = taken(&mut session, "\n  Fix the failing test  \nIt fails on CI.");
    assert_eq!(titles(&effects), ["Fix the failing test"]);
    assert!(titles(&taken(&mut session, "And the other one")).is_empty());
}

#[test]
fn a_long_first_line_is_cut_to_a_title() {
    let mut session = session();
    let line = "word ".repeat(30);
    let title = titles(&taken(&mut session, &line)).remove(0);
    assert!(title.chars().count() <= 60, "{title}");
    assert!(title.ends_with('…'), "{title}");
}

#[test]
fn the_agent_s_title_replaces_the_prompt_s_but_not_one_the_user_set() {
    let mut session = session();
    taken(&mut session, "Fix the test");
    let agent = session.agent(AgentEvent::Titled {
        title: "Off-by-one in last".into(),
        by_user: false,
    });
    assert_eq!(titles(&agent), ["Off-by-one in last"]);
    assert_eq!(
        titles(&session.retitle("Release prep".into())),
        ["Release prep"]
    );
    let ignored = session.agent(AgentEvent::Titled {
        title: "Something else".into(),
        by_user: false,
    });
    assert!(titles(&ignored).is_empty());
    assert_eq!(session.title(), Some("Release prep"));
}

#[test]
fn a_session_titled_already_keeps_its_title_when_a_prompt_is_taken() {
    let mut session = session();
    session.agent(AgentEvent::Titled {
        title: "Stored title".into(),
        by_user: true,
    });
    assert!(titles(&taken(&mut session, "hello")).is_empty());
    let same = session.agent(AgentEvent::Titled {
        title: "Stored title".into(),
        by_user: true,
    });
    assert!(
        titles(&same).is_empty(),
        "an unchanged title is not told again"
    );
}

#[test]
fn a_keyed_prompt_cancelled_before_the_agent_took_it_may_be_resent() {
    let mut session = session();
    session.prompt(RequestId(1), keyed("x", "k"));
    session.cancel();
    session.agent(AgentEvent::Exited);
    let again = session.prompt(RequestId(2), keyed("x", "k"));
    assert_eq!(sent(&again).len(), 1, "it never ran, so its key is unused");
}

#[test]
fn v2_a_keyed_prompt_taken_then_failed_for_a_sign_in_is_answered_with_its_message_id() {
    let mut session = v2();
    let first = sent(&session.prompt(RequestId(1), keyed("x", "k")))[0]
        .0
        .clone();
    session.agent(AgentEvent::Taken { id: first.clone() });
    session.agent(signed_out());
    let again = session.prompt(RequestId(2), keyed("x", "k"));
    assert!(
        sent(&again).is_empty(),
        "it was inserted, so it is not inserted again"
    );
    assert_eq!(responses(&again), [(2, Outcome::Inserted(first))]);
}

fn thinking(current: &str) -> Vec<SessionConfigOption> {
    vec![SessionConfigOption::select(
        "thought_level",
        "Thinking",
        current.to_string(),
        vec![
            SessionConfigSelectOption::new("low", "Low"),
            SessionConfigSelectOption::new("high", "High"),
        ],
    )]
}

fn configured(effects: &[Effect]) -> Vec<(u64, Result<Vec<SessionConfigOption>, String>)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Configured { request, result } => Some((request.0, result.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_config_option_the_agent_offers_is_set_through_the_agent_and_answered_with_every_option() {
    let mut session = session();
    session.offer(thinking("low"));
    let asked = session.set_config_option(RequestId(1), "thought_level".into(), "high".into());
    let told = commands(&asked);
    let [
        AgentCommand::SetConfigOption {
            change,
            config,
            value,
        },
    ] = told.as_slice()
    else {
        panic!("the agent is told once: {asked:?}");
    };
    assert_eq!(config.0.as_ref(), "thought_level");
    assert_eq!(value, &SessionConfigOptionValue::from("high"));
    let done = session.agent(AgentEvent::ConfigOptions {
        options: thinking("high"),
        change: Some(*change),
    });
    assert_eq!(configured(&done), [(1, Ok(thinking("high")))]);
    assert!(
        done.iter()
            .all(|effect| !matches!(effect, Effect::Update { .. })),
        "the response carries the options; no update repeats them"
    );
    assert_eq!(session.config_options(), thinking("high"));
}

#[test]
fn a_config_option_the_agent_does_not_offer_is_refused_without_asking_the_agent() {
    let mut session = session();
    session.offer(thinking("low"));
    let asked = session.set_config_option(RequestId(1), "model".into(), "x".into());
    assert!(commands(&asked).is_empty());
    assert!(matches!(configured(&asked).as_slice(), [(1, Err(_))]));
}

#[test]
fn a_value_the_option_does_not_list_is_refused_without_asking_the_agent() {
    let mut session = session();
    session.offer(thinking("low"));
    let asked = session.set_config_option(RequestId(1), "thought_level".into(), "max".into());
    assert!(commands(&asked).is_empty());
    assert!(matches!(configured(&asked).as_slice(), [(1, Err(_))]));
}

#[test]
fn a_change_the_agent_refuses_is_answered_with_its_reason() {
    let mut session = session();
    session.offer(thinking("low"));
    let asked = session.set_config_option(RequestId(1), "thought_level".into(), "high".into());
    let told = commands(&asked);
    let [AgentCommand::SetConfigOption { change, .. }] = told.as_slice() else {
        panic!("the agent is told once");
    };
    let done = session.agent(AgentEvent::ConfigRefused {
        change: *change,
        error: "no".into(),
    });
    assert_eq!(configured(&done), [(1, Err("no".to_string()))]);
    assert_eq!(session.config_options(), thinking("low"));
}

#[test]
fn options_the_agent_changes_on_its_own_are_told_as_an_update() {
    let mut session = session();
    session.offer(thinking("low"));
    let told = session.agent(AgentEvent::ConfigOptions {
        options: thinking("high"),
        change: None,
    });
    assert_eq!(
        told,
        [Effect::Update {
            session: SessionId::new("s"),
            update: SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(thinking("high"))),
        }]
    );
}

#[test]
fn compactions_are_told_only_to_a_client_that_takes_them() {
    use agent_client_protocol::v1::schema::{
        CompactionStatus, CompactionSummaryChunk, CompactionUpdate,
    };
    let updates = [
        SessionUpdate::CompactionUpdate(CompactionUpdate::new("c1", CompactionStatus::Completed)),
        SessionUpdate::CompactionSummaryChunk(CompactionSummaryChunk::new(
            "c1",
            ContentBlock::from("summary".to_string()),
        )),
    ];
    for compaction in [false, true] {
        let mut session = Session::new(
            SessionId::new("s"),
            ClientView {
                compaction,
                ..ClientView::default()
            },
        );
        for update in &updates {
            let effects = session.agent(AgentEvent::Update {
                session: SessionId::new("s"),
                update: update.clone(),
            });
            let told = effects
                == [Effect::Update {
                    session: SessionId::new("s"),
                    update: update.clone(),
                }];
            assert_eq!(told, compaction, "{update:?} with compaction {compaction}");
            assert!(told || effects.is_empty());
        }
    }
}

#[test]
fn an_idle_checkpoint_retains_session_grants_and_accepted_keys_after_reconstruction() {
    let mut original = session();
    original.prompt(RequestId(1), keyed("work", "accepted"));
    original.agent(AgentEvent::Asked {
        ask: AskId("a".into()),
        question: permission(Some("rule")),
    });
    original.answered(
        AskId("a".into()),
        Answer::Selected {
            option: "always".into(),
        },
    );
    original.agent(ended());
    let saved = original.checkpoint().unwrap();
    let encoded = serde_json::to_string(&saved).unwrap();
    let saved = serde_json::from_str(&encoded).unwrap();
    let mut restored = session();
    restored.restore(&saved).unwrap();
    let replay = restored.prompt(RequestId(2), keyed("work", "accepted"));
    assert!(sent(&replay).is_empty());
    assert_eq!(
        responses(&replay),
        [(2, Outcome::Stopped(StopReason::EndTurn))]
    );
    let permission = restored.agent(AgentEvent::Asked {
        ask: AskId("b".into()),
        question: permission(Some("rule")),
    });
    assert!(permission.iter().any(|effect| matches!(effect, Effect::Agent(AgentCommand::Answer {answer:Answer::Selected {option},..}) if option == "always")));
}

#[test]
fn checkpoints_refuse_busy_sessions_and_cannot_move_grants_to_another_conversation() {
    let mut busy = session();
    busy.prompt(RequestId(1), submit("working"));
    assert!(busy.checkpoint().is_err());
    let saved = session().checkpoint().unwrap();
    assert!(busy.restore(&saved).is_err());
    let mut other = Session::new(SessionId::new("other"), ClientView::default());
    assert!(other.restore(&saved).is_err());
}

#[test]
fn restoring_configuration_refuses_unavailable_choices_without_mutating_the_session() {
    let mut original = session();
    original.offer(thinking("high"));
    let saved = original.checkpoint().unwrap();
    let mut restored = session();
    assert!(restored.restore(&saved).is_err());
    restored.offer(thinking("low"));
    assert!(restored.restore(&saved).is_err());
    let mut plan = restored.restoration(&saved).unwrap();
    assert_eq!(
        plan.next(&restored).unwrap(),
        Some((
            "thought_level".into(),
            SessionConfigOptionValue::from("high")
        ))
    );
    restored.agent(AgentEvent::ConfigOptions {
        options: thinking("high"),
        change: None,
    });
    plan.finish(&mut restored).unwrap();
    assert_eq!(
        restored.config_options(),
        thinking("high"),
        "the backend applied the restored choice"
    );
}

#[test]
fn checkpoint_restoration_keeps_v2_accepted_message_ids() {
    let view = ClientView {
        protocol: Protocol::V2,
        ..ClientView::default()
    };
    let mut original = Session::new(SessionId::new("s"), view);
    let given = sent(&original.prompt(RequestId(1), keyed("work", "accepted")))[0]
        .0
        .clone();
    original.agent(AgentEvent::Taken { id: given.clone() });
    original.agent(ended());
    let saved = original.checkpoint().unwrap();
    let mut restored = Session::new(SessionId::new("s"), view);
    restored.restore(&saved).unwrap();
    let effects = restored.prompt(RequestId(2), keyed("work", "accepted"));
    assert!(sent(&effects).is_empty());
    assert_eq!(responses(&effects), [(2, Outcome::Inserted(given))]);
}

#[test]
fn an_idle_query_covers_unrun_and_accepted_prompts_without_requiring_history() {
    let mut live = Session::new(
        SessionId::new("s"),
        ClientView {
            protocol: Protocol::V2,
            ..ClientView::default()
        },
    );
    assert!(live.is_idle(), "a fresh session has no transcript yet");
    let first = sent(&live.prompt(RequestId(1), keyed("first", "one")))[0]
        .0
        .clone();
    assert!(!live.is_idle());
    live.agent(AgentEvent::Taken { id: first.clone() });
    assert!(!live.is_idle(), "insertion is not completion");
    live.prompt(RequestId(2), keyed("second", "two"));
    assert!(!live.is_idle(), "an accepted prompt can still be held");
    let second = sent(&live.agent(ended()))[0].0.clone();
    assert!(!live.is_idle(), "the next turn is already waiting");
    live.agent(AgentEvent::Taken { id: second });
    live.agent(ended());
    assert!(live.is_idle());
    let retry = live.prompt(RequestId(3), keyed("first", "one"));
    assert_eq!(responses(&retry), [(3, Outcome::Inserted(first))]);
    assert!(live.is_idle(), "an idempotent retry starts no turn");
    live.agent(AgentEvent::Asked {
        ask: AskId("later".into()),
        question: permission(None),
    });
    assert!(!live.is_idle(), "a question can outlive the turn");
    live.answered(
        AskId("later".into()),
        Answer::Selected {
            option: "once".into(),
        },
    );
    assert!(live.is_idle());
}

#[test]
fn unsupported_checkpoints_and_open_questions_leave_existing_state_unchanged() {
    let mut restored = session();
    let before = restored.checkpoint().unwrap();
    for encoded in ["2:future", "1:not json"] {
        let unsupported = serde_json::from_value(serde_json::json!(encoded)).unwrap();
        assert!(restored.restore(&unsupported).is_err());
        assert_eq!(restored.checkpoint().unwrap(), before);
    }
    restored.agent(AgentEvent::Asked {
        ask: AskId("a".into()),
        question: permission(Some("pending")),
    });
    assert!(restored.checkpoint().is_err());
    assert!(restored.restore(&before).is_err());
}

#[test]
fn restoration_defers_dependent_choices_until_the_model_makes_them_available() {
    fn model(current: &str) -> SessionConfigOption {
        SessionConfigOption::select(
            "model",
            "Model",
            current.to_string(),
            vec![
                SessionConfigSelectOption::new("base", "Base"),
                SessionConfigSelectOption::new("large", "Large"),
            ],
        )
    }
    let mut original = session();
    let mut options = thinking("high");
    options.push(model("large"));
    original.offer(options);
    let saved = original.checkpoint().unwrap();
    let mut restored = session();
    restored.offer(vec![
        SessionConfigOption::select(
            "thought_level",
            "Thinking",
            "low",
            vec![SessionConfigSelectOption::new("low", "Low")],
        ),
        model("base"),
    ]);
    let mut plan = restored.restoration(&saved).unwrap();
    assert_eq!(
        plan.next(&restored).unwrap(),
        Some(("model".into(), "large".into()))
    );
    let mut options = thinking("low");
    options.push(model("large"));
    restored.offer(options);
    assert_eq!(
        plan.next(&restored).unwrap(),
        Some(("thought_level".into(), "high".into()))
    );
    let mut options = thinking("high");
    options.push(model("large"));
    restored.offer(options);
    assert_eq!(plan.next(&restored).unwrap(), None);
    plan.finish(&mut restored).unwrap();
}

#[test]
fn a_backend_that_changes_only_option_labels_does_not_make_restoration_progress() {
    let mut original = session();
    original.offer(thinking("high"));
    let saved = original.checkpoint().unwrap();
    let mut restored = session();
    restored.offer(thinking("low"));
    let mut plan = restored.restoration(&saved).unwrap();
    assert!(plan.next(&restored).unwrap().is_some());
    let mut unchanged = thinking("low");
    unchanged[0].name = "Different label".into();
    restored.offer(unchanged);
    assert!(plan.next(&restored).is_err());
}

#[test]
fn checkpoints_wait_until_configuration_requests_are_answered() {
    let mut live = session();
    live.offer(thinking("low"));
    let saved = live.checkpoint().unwrap();
    live.set_config_option(
        RequestId(7),
        SessionConfigId::new("thought_level"),
        "high".into(),
    );
    assert!(live.checkpoint().is_err());
    assert!(live.restore(&saved).is_err());
    live.agent(AgentEvent::ConfigRefused {
        change: ChangeId(7),
        error: "not now".into(),
    });
    assert!(live.checkpoint().is_ok());
    live.set_config_option(
        RequestId(8),
        SessionConfigId::new("thought_level"),
        "high".into(),
    );
    live.agent(AgentEvent::ConfigOptions {
        options: thinking("high"),
        change: Some(ChangeId(8)),
    });
    assert!(live.checkpoint().is_ok());
}

#[cfg(feature = "v2")]
#[test]
fn a_backend_that_stops_accounting_for_reported_work_leaves_unreported_work_saying_coverage_was_lost()
 {
    let mut live = session();
    live.agent(AgentEvent::Background {
        work: Some(Vec::new()),
    });

    live.agent(AgentEvent::Background { work: None });

    assert_eq!(
        serde_json::to_value(live.background()).unwrap(),
        serde_json::json!([{"type": "_acp-adapter/unreported-work", "reason": "coverage_lost"}])
    );
}

#[cfg(feature = "v2")]
#[test]
fn checkpoints_refuse_background_work_and_lost_coverage_until_an_empty_snapshot() {
    let mut live = session();
    live.agent(AgentEvent::Background {
        work: Some(vec![unknown_background()]),
    });
    assert!(live.checkpoint().is_err());
    live.agent(AgentEvent::Background { work: None });
    assert!(live.checkpoint().is_err());
    live.agent(AgentEvent::Background {
        work: Some(Vec::new()),
    });
    assert!(live.checkpoint().is_ok());
}

#[cfg(feature = "v2")]
#[test]
fn only_a_turn_the_agent_runs_on_its_own_keeps_background_work_from_being_idle() {
    for (work, idle) in [
        (vec![named_work()], true),
        (vec![unreported_work("uncertain")], true),
        (vec![unreported_work("coverage_lost")], true),
        (vec![named_work(), unreported_work("uncertain")], true),
        (vec![unreported_work("native_running")], false),
        (vec![named_work(), unreported_work("native_running")], false),
        (vec![unreported_work("a reason added later")], false),
    ] {
        let mut live = session();
        live.agent(AgentEvent::Background {
            work: Some(work.clone()),
        });
        assert_eq!(live.is_idle(), idle, "{work:?}");
        assert!(live.checkpoint().is_err(), "{work:?}");
    }
}

#[cfg(feature = "v2")]
#[test]
fn an_accepted_prompt_is_waited_for_beside_named_background_work() {
    let mut live = session();
    live.agent(AgentEvent::Background {
        work: Some(vec![named_work()]),
    });
    live.prompt(RequestId(1), submit("next"));
    assert!(!live.is_idle());
    live.agent(ended());
    assert!(live.is_idle());
}

fn async_question() -> AgentEvent {
    AgentEvent::Asked {
        ask: AskId("async-1".into()),
        question: Question::Prompt {
            session: SessionId::new("s"),
            tool_call: ToolCallUpdate::new("q1", ToolCallUpdateFields::new()),
            questions: vec![crate::adapter::ChoiceQuestion {
                question: "Where?".into(),
                header: None,
                multiple: false,
                options: vec![crate::adapter::ChoiceOption {
                    label: "staging".into(),
                    description: None,
                }],
            }],
        },
    }
}

#[test]
fn async_questions_do_not_block_work_and_survive_normal_turn_completion() {
    let mut s = Session::new(
        SessionId::new("s"),
        ClientView {
            protocol: Protocol::V2,
            ..ClientView::default()
        },
    );
    s.prompt(RequestId(1), submit("work"));
    let asking = s.agent(async_question());
    assert!(!asking.iter().any(|e| matches!(e, Effect::State(_))));
    let completed = s.agent(ended());
    assert!(
        !completed
            .iter()
            .any(|e| matches!(e, Effect::Withdraw { .. }))
    );
    assert!(
        s.checkpoint().is_err(),
        "an unanswered question is not idle state to checkpoint"
    );
    let answer = s.answered(
        AskId("async-1".into()),
        Answer::Chosen {
            answers: vec![vec!["staging".into()]],
        },
    );
    assert_eq!(sent(&answer).len(), 1);
    assert!(sent(&answer)[0].1.contains("Where?"));
    assert!(sent(&answer)[0].1.contains("staging"));
    assert!(
        responses(&answer).is_empty(),
        "the reply is not an ACP prompt request"
    );
    assert!(
        s.answered(AskId("async-1".into()), Answer::Cancelled)
            .is_empty()
    );
}

#[test]
fn an_async_answer_waits_behind_existing_prompts_without_interrupting() {
    let mut s = session();
    s.prompt(RequestId(1), submit("work"));
    s.prompt(RequestId(2), submit("already queued"));
    s.agent(async_question());
    let answer = s.answered(
        AskId("async-1".into()),
        Answer::Chosen {
            answers: vec![vec!["staging".into()]],
        },
    );
    assert!(commands(&answer).is_empty());
    assert_eq!(s.held().len(), 2);
    assert_eq!(sent(&s.agent(ended()))[0].1, "already queued");
    assert!(sent(&s.agent(ended()))[0].1.contains("staging"));
}

#[test]
fn closing_an_idle_session_with_an_async_question_withdraws_it() {
    let mut s = session();
    s.agent(async_question());
    assert!(
        s.close()
            .iter()
            .any(|e| matches!(e, Effect::Withdraw { .. }))
    );
    assert!(
        s.answered(AskId("async-1".into()), Answer::Cancelled)
            .is_empty()
    );
}

#[test]
fn a_blocking_question_still_requires_action_when_an_async_question_is_open() {
    let mut s = Session::new(
        SessionId::new("s"),
        ClientView {
            protocol: Protocol::V2,
            ..ClientView::default()
        },
    );
    s.prompt(RequestId(1), submit("work"));
    s.agent(async_question());
    let asking = s.agent(AgentEvent::Asked {
        ask: AskId("blocking".into()),
        question: permission(None),
    });
    assert!(asking.contains(&Effect::State(Activity::RequiresAction)));
    let answer = s.answered(AskId("blocking".into()), Answer::Cancelled);
    assert!(answer.contains(&Effect::State(Activity::Running)));
}

#[test]
fn cancelling_a_turn_with_an_async_question_drops_the_question_and_late_answers() {
    let mut s = session();
    s.prompt(RequestId(1), submit("work"));
    s.agent(async_question());
    assert!(
        s.cancel()
            .iter()
            .any(|e| matches!(e, Effect::Withdraw { .. }))
    );
    assert!(
        s.answered(
            AskId("async-1".into()),
            Answer::Chosen {
                answers: vec![vec!["staging".into()]]
            }
        )
        .is_empty()
    );
}

#[test]
fn a_finished_turn_cancels_native_questions_as_well_as_the_client_request() {
    let mut s = asking();
    let effects = s.agent(ended());
    assert!(commands(&effects).iter().any(|c| matches!(
        c,
        AgentCommand::Answer {
            answer: Answer::Cancelled,
            ..
        }
    )));
}

#[test]
fn an_async_question_has_a_titled_transcript_call_before_and_after_answering() {
    let mut s = session();
    let question = crate::codex::asks::async_question(&serde_json::json!({ "id": "q1", "delivery": "async", "questions": [{ "title": "Where?", "options": ["staging"] }] }), SessionId::new("s")).unwrap();
    let asking = s.agent(AgentEvent::Asked {
        ask: AskId("q1".into()),
        question,
    });
    assert!(asking.iter().any(|e| matches!(e, Effect::Update { update: SessionUpdate::ToolCall(call), .. } if call.title == "Where?" && call.raw_input.is_some())));
    let answered = s.answered(
        AskId("q1".into()),
        Answer::Chosen {
            answers: vec![vec!["staging".into()]],
        },
    );
    assert!(answered.iter().any(|e| matches!(e, Effect::Update { update: SessionUpdate::ToolCallUpdate(call), .. } if call.fields.raw_output.is_some())));
}

// Prompts sent during a turn are delivered as they ask: held until the turn
// ends, or given to an agent that takes them into its running turn.

/// An agent that takes `next` prompts into its turn, ends its turn for `now`
/// ones, and gives back one it was given, as Claude Code does.
const TAKES_IN: Delivering = Delivering {
    now: Delivery::Now,
    next: Delivery::Next,
    recall: true,
};

/// An agent that takes both into its turn and gives nothing back, as Codex
/// does.
const FOLDS: Delivering = Delivering {
    now: Delivery::Next,
    next: Delivery::Next,
    recall: false,
};

/// A session whose turn for "first" the agent took, with `held` sent after
/// it to be delivered later.
fn running(mut session: Session, held: &[&str]) -> (Session, PromptId) {
    let first = session.prompt(RequestId(1), submit("first"));
    let (id, _) = sent(&first)[0].clone();
    session.agent(AgentEvent::Taken { id: id.clone() });
    for (n, prompt) in held.iter().enumerate() {
        session.prompt(RequestId(2 + n as u64), submit(prompt));
    }
    (session, id)
}

fn delivered_as(prompt: &str, delivery: Delivery) -> Submit {
    Submit {
        delivery,
        ..submit(prompt)
    }
}

/// The prompts the effects deliver into the turn, by their text.
fn delivered(effects: &[Effect]) -> Vec<(PromptId, String, Delivery)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Agent(AgentCommand::Deliver {
                id,
                prompt,
                delivery,
                ..
            }) => match &prompt[0] {
                ContentBlock::Text(text) => Some((id.clone(), text.text.clone(), *delivery)),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn withdrawn_prompts(effects: &[Effect]) -> Vec<PromptId> {
    commands(effects)
        .into_iter()
        .flat_map(|command| match command {
            AgentCommand::Withdraw { ids } => ids,
            _ => Vec::new(),
        })
        .collect()
}

fn queued(session: &Session) -> Vec<(String, Delivery)> {
    session
        .held()
        .iter()
        .map(|held| (held_text(held), held.delivery))
        .collect()
}

/// A session of `delivering` whose turn for "first" runs, with "second"
/// delivered into it as `delivery`; and the id of "second".
fn delivering(delivering: Delivering, delivery: Delivery) -> (Session, PromptId) {
    let (mut session, _) = running(session().with_delivering(delivering), &[]);
    let effects = session.prompt(RequestId(2), delivered_as("second", delivery));
    let (id, _, _) = delivered(&effects)[0].clone();
    (session, id)
}

#[test]
fn a_later_prompt_is_held_even_by_an_agent_that_takes_prompts_in() {
    let (mut session, _) = running(session().with_delivering(TAKES_IN), &[]);
    let effects = session.prompt(RequestId(2), submit("second"));
    assert!(delivered(&effects).is_empty());
    assert!(sent(&effects).is_empty());
    assert_eq!(queued(&session), [("second".into(), Delivery::Later)]);
}

#[test]
fn a_next_or_now_prompt_is_delivered_into_the_running_turn_at_once() {
    for delivery in [Delivery::Next, Delivery::Now] {
        let (mut session, _) = running(session().with_delivering(TAKES_IN), &[]);
        let effects = session.prompt(RequestId(2), delivered_as("second", delivery));
        let delivered: Vec<(String, Delivery)> = delivered(&effects)
            .into_iter()
            .map(|(_, text, delivery)| (text, delivery))
            .collect();
        assert_eq!(delivered, [("second".into(), delivery)]);
        assert_eq!(
            queued(&session),
            [("second".into(), delivery)],
            "listed until the agent takes it in"
        );
        assert!(responses(&effects).is_empty());
    }
}

#[test]
fn delivering_a_prompt_never_interrupts_the_turn() {
    for delivery in [Delivery::Next, Delivery::Now] {
        for agent in [TAKES_IN, FOLDS, Delivering::HOLD] {
            let (mut session, _) = running(session().with_delivering(agent), &[]);
            let effects = session.prompt(RequestId(2), delivered_as("second", delivery));
            assert!(!commands(&effects).contains(&AgentCommand::Interrupt));
        }
    }
}

#[test]
fn an_agent_that_takes_no_prompt_in_holds_next_and_now_prompts_until_the_turn_ends() {
    let (mut session, _) = running(session(), &[]);
    let effects = session.prompt(RequestId(2), delivered_as("second", Delivery::Now));
    assert!(delivered(&effects).is_empty());
    assert_eq!(queued(&session), [("second".into(), Delivery::Later)]);
    assert_eq!(sent(&session.agent(ended()))[0].1, "second");
}

#[test]
fn an_agent_that_cannot_end_its_turn_at_a_step_takes_a_now_prompt_as_next() {
    let (_, _) = delivering(FOLDS, Delivery::Now);
    let (mut session, _) = running(session().with_delivering(FOLDS), &[]);
    let effects = session.prompt(RequestId(2), delivered_as("second", Delivery::Now));
    assert_eq!(delivered(&effects)[0].2, Delivery::Next);
}

#[test]
fn a_prompt_is_delivered_only_once_the_agent_took_the_turn_s_own() {
    let mut session = session().with_delivering(TAKES_IN);
    let first = session.prompt(RequestId(1), submit("first"));
    let (id, _) = sent(&first)[0].clone();
    let effects = session.prompt(RequestId(2), delivered_as("second", Delivery::Next));
    assert!(delivered(&effects).is_empty());

    let taken = session.agent(AgentEvent::Taken { id });
    assert_eq!(delivered(&taken)[0].1, "second");
}

#[test]
fn on_an_idle_session_every_delivery_is_an_ordinary_prompt() {
    for delivery in [Delivery::Now, Delivery::Next, Delivery::Later] {
        let mut session = session().with_delivering(TAKES_IN);
        let effects = session.prompt(RequestId(1), delivered_as("go", delivery));
        assert_eq!(sent(&effects)[0].1, "go");
        assert!(delivered(&effects).is_empty());
    }
}

#[test]
fn a_now_prompt_goes_ahead_of_next_prompts_delivered_before_it() {
    let (mut session, _) = running(session().with_delivering(TAKES_IN), &[]);
    session.prompt(RequestId(2), delivered_as("next", Delivery::Next));
    session.prompt(RequestId(3), delivered_as("now", Delivery::Now));
    session.prompt(RequestId(4), submit("later"));
    assert_eq!(
        queued(&session),
        [
            ("now".into(), Delivery::Now),
            ("next".into(), Delivery::Next),
            ("later".into(), Delivery::Later),
        ]
    );
}

#[test]
fn a_delivered_prompt_the_agent_takes_in_leaves_the_queue_and_is_answered_with_the_turn() {
    let (mut session, id) = delivering(TAKES_IN, Delivery::Next);
    let taken = session.agent(AgentEvent::Taken { id });
    assert!(taken.contains(&Effect::QueueChanged));
    assert!(session.held().is_empty());
    assert!(
        responses(&taken).is_empty(),
        "v1 answers when the turn ends"
    );

    let effects = session.agent(ended());
    assert_eq!(
        responses(&effects),
        [
            (1, Outcome::Stopped(StopReason::EndTurn)),
            (2, Outcome::Stopped(StopReason::EndTurn)),
        ]
    );
    assert!(sent(&effects).is_empty());
    assert!(!session.busy());
}

#[test]
fn a_now_prompt_ends_the_turn_and_is_answered_when_its_own_turn_ends() {
    let (mut session, id) = delivering(TAKES_IN, Delivery::Now);

    let effects = session.agent(ended());
    assert_eq!(
        responses(&effects),
        [(1, Outcome::Stopped(StopReason::EndTurn))],
        "the turn it ended is answered as it ended"
    );
    assert!(sent(&effects).is_empty(), "the agent runs it by itself");
    assert!(session.busy());
    assert!(session.held().is_empty());

    session.agent(AgentEvent::Taken { id });
    let effects = session.agent(ended());
    assert_eq!(
        responses(&effects),
        [(2, Outcome::Stopped(StopReason::EndTurn))]
    );
}

#[test]
fn a_delivered_prompt_the_turn_did_not_take_starts_the_next_turn_without_being_sent_again() {
    let (mut session, _) = running(session().with_delivering(TAKES_IN), &[]);
    let effects = session.prompt(RequestId(2), delivered_as("second", Delivery::Next));
    let (second, _, _) = delivered(&effects)[0].clone();
    session.prompt(RequestId(3), delivered_as("third", Delivery::Next));

    let effects = session.agent(ended());
    assert_eq!(
        responses(&effects),
        [(1, Outcome::Stopped(StopReason::EndTurn))]
    );
    assert!(sent(&effects).is_empty(), "the agent runs it by itself");
    assert!(effects.contains(&Effect::QueueChanged));

    session.agent(AgentEvent::Taken { id: second });
    let effects = session.agent(ended());
    assert_eq!(
        responses(&effects),
        [(2, Outcome::Stopped(StopReason::EndTurn))]
    );
    assert!(session.busy(), "third is the agent's to run next");
}

#[test]
fn held_prompts_run_after_the_delivered_ones() {
    let (mut session, _) = running(session().with_delivering(TAKES_IN), &["later"]);
    let effects = session.prompt(RequestId(3), delivered_as("next", Delivery::Next));
    let (next, _, _) = delivered(&effects)[0].clone();
    let effects = session.agent(ended());
    assert!(sent(&effects).is_empty());
    session.agent(AgentEvent::Taken { id: next });
    assert_eq!(sent(&session.agent(ended()))[0].1, "later");
}

#[test]
fn a_delivered_prompt_is_asked_back_to_be_removed_and_removed_once_the_agent_gives_it_back() {
    let (mut session, id) = delivering(TAKES_IN, Delivery::Next);
    let effects = session.remove(RequestId(9), &id);
    assert_eq!(withdrawn_prompts(&effects), std::slice::from_ref(&id));
    assert!(
        removals(&effects).is_empty(),
        "answered once the agent answers"
    );
    assert_eq!(session.held().len(), 1, "still queued until then");

    let effects = session.agent(AgentEvent::Recalled { id, recalled: true });
    assert_eq!(removals(&effects), [(9, true)]);
    assert_eq!(
        responses(&effects),
        [(2, Outcome::Stopped(StopReason::Cancelled))]
    );
    assert!(effects.contains(&Effect::QueueChanged));
    assert!(session.held().is_empty());
}

#[test]
fn a_delivered_prompt_the_agent_keeps_is_not_removed_and_stays_queued_until_taken_in() {
    let (mut session, id) = delivering(TAKES_IN, Delivery::Next);
    session.remove(RequestId(9), &id);
    let effects = session.agent(AgentEvent::Recalled {
        id: id.clone(),
        recalled: false,
    });
    assert_eq!(removals(&effects), [(9, false)]);
    assert!(responses(&effects).is_empty());
    assert_eq!(queued(&session), [("second".into(), Delivery::Next)]);

    let taken = session.agent(AgentEvent::Taken { id });
    assert!(session.held().is_empty());
    assert!(taken.contains(&Effect::QueueChanged));
}

#[test]
fn an_agent_that_gives_nothing_back_keeps_a_delivered_prompt() {
    let (mut session, id) = delivering(FOLDS, Delivery::Next);
    let effects = session.remove(RequestId(9), &id);
    assert_eq!(removals(&effects), [(9, false)]);
    assert!(withdrawn_prompts(&effects).is_empty());

    let effects = session.deliver(RequestId(10), &id, Delivery::Later);
    assert_eq!(redeliveries(&effects), [(10, Redelivery::Kept)]);
    assert!(withdrawn_prompts(&effects).is_empty());
    assert_eq!(queued(&session), [("second".into(), Delivery::Next)]);
}

#[test]
fn changing_a_held_prompt_to_next_delivers_it_at_once() {
    let (mut session, _) = running(session().with_delivering(TAKES_IN), &["second"]);
    let id = session.held()[0].id.clone();
    let effects = session.deliver(RequestId(9), &id, Delivery::Next);
    assert_eq!(redeliveries(&effects), [(9, Redelivery::Changed)]);
    assert_eq!(delivered(&effects), [(id, "second".into(), Delivery::Next)]);
    assert!(effects.contains(&Effect::QueueChanged));
    assert_eq!(queued(&session), [("second".into(), Delivery::Next)]);
}

#[test]
fn changing_a_held_prompt_for_an_agent_that_takes_no_prompt_in_leaves_it_held() {
    let (mut session, _) = running(session(), &["second"]);
    let id = session.held()[0].id.clone();
    let effects = session.deliver(RequestId(9), &id, Delivery::Now);
    assert_eq!(redeliveries(&effects), [(9, Redelivery::Changed)]);
    assert!(delivered(&effects).is_empty());
    assert_eq!(queued(&session), [("second".into(), Delivery::Later)]);
}

#[test]
fn changing_a_delivered_prompt_asks_it_back_and_delivers_it_again() {
    let (mut session, id) = delivering(TAKES_IN, Delivery::Now);
    let effects = session.deliver(RequestId(9), &id, Delivery::Next);
    assert_eq!(withdrawn_prompts(&effects), std::slice::from_ref(&id));
    assert!(redeliveries(&effects).is_empty());
    assert!(delivered(&effects).is_empty());

    let effects = session.agent(AgentEvent::Recalled {
        id: id.clone(),
        recalled: true,
    });
    assert_eq!(redeliveries(&effects), [(9, Redelivery::Changed)]);
    assert_eq!(delivered(&effects), [(id, "second".into(), Delivery::Next)]);
    assert!(responses(&effects).is_empty(), "its request still waits");
    assert_eq!(queued(&session), [("second".into(), Delivery::Next)]);
}

#[test]
fn changing_a_delivered_prompt_to_later_holds_it_once_given_back() {
    let (mut session, id) = delivering(TAKES_IN, Delivery::Next);
    session.deliver(RequestId(9), &id, Delivery::Later);
    let effects = session.agent(AgentEvent::Recalled { id, recalled: true });
    assert_eq!(redeliveries(&effects), [(9, Redelivery::Changed)]);
    assert!(delivered(&effects).is_empty());
    assert_eq!(queued(&session), [("second".into(), Delivery::Later)]);
    assert_eq!(sent(&session.agent(ended()))[0].1, "second");
}

#[test]
fn changing_a_delivered_prompt_to_the_delivery_it_has_changes_nothing() {
    let (mut session, id) = delivering(TAKES_IN, Delivery::Next);
    let effects = session.deliver(RequestId(9), &id, Delivery::Next);
    assert_eq!(redeliveries(&effects), [(9, Redelivery::Changed)]);
    assert!(commands(&effects).is_empty());
}

#[test]
fn a_prompt_the_agent_keeps_when_asked_back_is_answered_as_taken() {
    let (mut session, id) = delivering(TAKES_IN, Delivery::Now);
    session.deliver(RequestId(9), &id, Delivery::Next);
    let effects = session.agent(AgentEvent::Recalled {
        id: id.clone(),
        recalled: false,
    });
    assert_eq!(redeliveries(&effects), [(9, Redelivery::Taken)]);
    assert_eq!(queued(&session), [("second".into(), Delivery::Now)]);
}

#[test]
fn a_prompt_taken_in_before_the_agent_answers_is_answered_as_taken() {
    let (mut session, id) = delivering(TAKES_IN, Delivery::Next);
    session.remove(RequestId(9), &id);
    session.deliver(RequestId(10), &id, Delivery::Now);
    let taken = session.agent(AgentEvent::Taken { id: id.clone() });
    assert_eq!(removals(&taken), [(9, false)]);
    assert_eq!(redeliveries(&taken), [(10, Redelivery::Taken)]);
    assert!(session.held().is_empty());

    let late = session.agent(AgentEvent::Recalled {
        id,
        recalled: false,
    });
    assert!(late.is_empty(), "nothing waits on that answer any more");

    let effects = session.agent(ended());
    assert_eq!(
        responses(&effects),
        [
            (1, Outcome::Stopped(StopReason::EndTurn)),
            (2, Outcome::Stopped(StopReason::EndTurn)),
        ]
    );
}

#[test]
fn changing_a_prompt_the_agent_took_in_answers_taken_and_an_unknown_one_absent() {
    let (mut session, id) = delivering(TAKES_IN, Delivery::Next);
    session.agent(AgentEvent::Taken { id: id.clone() });
    let effects = session.deliver(RequestId(9), &id, Delivery::Later);
    assert_eq!(redeliveries(&effects), [(9, Redelivery::Taken)]);

    let effects = session.deliver(RequestId(10), &PromptId("nobody".into()), Delivery::Next);
    assert_eq!(redeliveries(&effects), [(10, Redelivery::Absent)]);
}

#[test]
fn the_next_turn_waits_for_the_agent_to_say_whether_it_gives_a_prompt_back() {
    let (mut session, id) = delivering(TAKES_IN, Delivery::Next);
    session.prompt(RequestId(3), submit("later"));
    session.deliver(RequestId(9), &id, Delivery::Later);

    let effects = session.agent(ended());
    assert!(sent(&effects).is_empty(), "the agent may still run it");
    assert!(!session.busy());

    let effects = session.agent(AgentEvent::Recalled { id, recalled: true });
    assert_eq!(sent(&effects)[0].1, "second");
    assert_eq!(queued(&session), [("later".into(), Delivery::Later)]);
}

#[test]
fn a_prompt_the_agent_keeps_after_the_turn_ended_runs_as_its_next_turn() {
    let (mut session, id) = delivering(TAKES_IN, Delivery::Next);
    session.remove(RequestId(9), &id);
    session.agent(ended());

    let effects = session.agent(AgentEvent::Recalled {
        id,
        recalled: false,
    });
    assert_eq!(removals(&effects), [(9, false)]);
    assert!(sent(&effects).is_empty(), "the agent runs it by itself");
    assert!(session.busy());
}

#[test]
fn a_turn_that_needs_a_sign_in_takes_back_the_delivered_prompts_and_holds_them() {
    let (mut session, _) = running(session().with_delivering(TAKES_IN), &[]);
    let mut ids = Vec::new();
    for (n, prompt) in ["second", "third"].into_iter().enumerate() {
        let effects = session.prompt(
            RequestId(2 + n as u64),
            delivered_as(prompt, Delivery::Next),
        );
        ids.push(delivered(&effects)[0].0.clone());
    }
    let effects = session.agent(AgentEvent::SignInRequired {
        error: "signed out".into(),
    });
    assert_eq!(withdrawn_prompts(&effects), ids);
    assert!(sent(&effects).is_empty(), "nothing runs before a sign-in");
    assert_eq!(
        queued(&session),
        [
            ("second".into(), Delivery::Next),
            ("third".into(), Delivery::Next)
        ]
    );
    assert_eq!(
        removals(&session.remove(RequestId(9), &ids[0])),
        [(9, true)],
        "held again, and removable at once"
    );
}

#[test]
fn a_keyed_prompt_taken_into_a_turn_is_not_run_again() {
    let (mut session, _) = running(session().with_delivering(TAKES_IN), &[]);
    let effects = session.prompt(
        RequestId(2),
        Submit {
            delivery: Delivery::Next,
            ..keyed("second", "k")
        },
    );
    let (second, _, _) = delivered(&effects)[0].clone();
    session.agent(AgentEvent::Taken { id: second });
    session.agent(ended());

    let resent = session.prompt(RequestId(3), keyed("second", "k"));
    assert!(sent(&resent).is_empty());
    assert_eq!(
        responses(&resent),
        [(3, Outcome::Stopped(StopReason::EndTurn))]
    );
}

#[test]
fn a_keyed_prompt_resent_after_the_turn_took_it_in_is_answered_with_that_turn() {
    let (mut session, _) = running(session().with_delivering(TAKES_IN), &[]);
    let effects = session.prompt(
        RequestId(2),
        Submit {
            delivery: Delivery::Next,
            ..keyed("second", "k")
        },
    );
    let (second, _, _) = delivered(&effects)[0].clone();
    session.agent(AgentEvent::Taken { id: second });

    let resent = session.prompt(RequestId(3), keyed("second", "k"));
    assert!(sent(&resent).is_empty());
    assert!(responses(&resent).is_empty(), "answered when the turn ends");
    let effects = session.agent(ended());
    assert_eq!(
        responses(&effects),
        [
            (1, Outcome::Stopped(StopReason::EndTurn)),
            (2, Outcome::Stopped(StopReason::EndTurn)),
            (3, Outcome::Stopped(StopReason::EndTurn)),
        ]
    );
}

#[test]
fn cancel_withdraws_the_delivered_prompts_from_the_agent_and_drops_them() {
    let (mut session, second) = delivering(TAKES_IN, Delivery::Next);

    let effects = session.cancel();
    assert_eq!(withdrawn_prompts(&effects), [second]);
    let commands = commands(&effects);
    assert!(
        commands
            .iter()
            .position(|c| matches!(c, AgentCommand::Withdraw { .. }))
            < commands.iter().position(|c| *c == AgentCommand::Interrupt),
        "withdrawn before the interrupt ends the agent's turn"
    );
    assert_eq!(
        responses(&effects),
        [(2, Outcome::Stopped(StopReason::Cancelled))]
    );
    assert!(session.held().is_empty());

    let ended = session.agent(ended());
    assert!(sent(&ended).is_empty());
    assert!(!session.busy());
}

#[test]
fn cancel_drops_a_prompt_being_asked_back_and_answers_its_requests() {
    let (mut session, id) = delivering(TAKES_IN, Delivery::Next);
    session.remove(RequestId(9), &id);
    let effects = session.cancel();
    assert_eq!(removals(&effects), [(9, true)]);
    assert_eq!(
        responses(&effects),
        [(2, Outcome::Stopped(StopReason::Cancelled))]
    );
    assert!(session.held().is_empty());
}

#[test]
fn delivered_prompts_are_sent_again_after_an_agent_that_exits_mid_turn() {
    let (mut session, _) = delivering(TAKES_IN, Delivery::Next);
    let effects = session.agent(AgentEvent::Exited);
    assert_eq!(sent(&effects)[0].1, "second");
}

#[test]
fn a_prompt_being_asked_back_from_an_agent_that_exits_becomes_what_was_asked() {
    let (mut session, id) = delivering(TAKES_IN, Delivery::Next);
    session.remove(RequestId(9), &id);
    let effects = session.agent(AgentEvent::Exited);
    assert_eq!(removals(&effects), [(9, true)]);
    assert!(sent(&effects).is_empty());
    assert!(session.held().is_empty());
}

#[test]
fn v2_a_delivered_prompt_is_answered_and_told_as_inserted_when_the_agent_takes_it() {
    let (mut session, _) = running(v2().with_delivering(TAKES_IN), &[]);
    let effects = session.prompt(RequestId(2), delivered_as("second", Delivery::Next));
    let (id, _, _) = delivered(&effects)[0].clone();

    let taken = session.agent(AgentEvent::Taken { id: id.clone() });
    assert_eq!(responses(&taken), [(2, Outcome::Inserted(id.clone()))]);
    assert!(taken.contains(&Effect::Inserted {
        id,
        prompt: text("second"),
    }));
    assert!(states(&taken).is_empty(), "the turn goes on");

    let effects = session.agent(ended());
    assert_eq!(
        states(&effects),
        [Activity::Idle(Ending::Stopped(StopReason::EndTurn))]
    );
}

#[test]
fn v2_a_delivered_prompt_the_turn_did_not_take_keeps_the_session_running() {
    let (mut session, _) = running(v2().with_delivering(TAKES_IN), &[]);
    session.prompt(RequestId(2), delivered_as("second", Delivery::Now));
    let effects = session.agent(ended());
    assert_eq!(
        states(&effects),
        [
            Activity::Idle(Ending::Stopped(StopReason::EndTurn)),
            Activity::Running
        ]
    );
}

/// A session whose turn for "first" runs, with "second" and "third"
/// delivered into it as `next`, and "second" asked back to be removed; and
/// the ids of "second" and "third".
fn second_asked_back() -> (Session, PromptId, PromptId) {
    let (mut session, _) = running(session().with_delivering(TAKES_IN), &[]);
    let effects = session.prompt(RequestId(2), delivered_as("second", Delivery::Next));
    let (second, _, _) = delivered(&effects)[0].clone();
    let effects = session.prompt(RequestId(3), delivered_as("third", Delivery::Next));
    let (third, _, _) = delivered(&effects)[0].clone();
    session.remove(RequestId(9), &second);
    (session, second, third)
}

#[test]
fn a_turn_that_ends_while_a_prompt_is_asked_back_starts_nothing_until_the_agent_answers() {
    let (mut session, second, _) = second_asked_back();
    session.agent(ended());

    let effects = session.agent(AgentEvent::Taken { id: second });
    assert_eq!(removals(&effects), [(9, false)]);
    let effects = session.agent(ended());
    assert_eq!(
        responses(&effects),
        [(2, Outcome::Stopped(StopReason::EndTurn))],
        "the turn the agent ran was the kept prompt's, not the one after it"
    );
}

#[test]
fn a_delivered_prompt_the_agent_runs_while_another_is_asked_back_is_its_turn() {
    let (mut session, second, third) = second_asked_back();
    session.agent(ended());

    session.agent(AgentEvent::Taken { id: third });
    let effects = session.agent(AgentEvent::Recalled {
        id: second,
        recalled: true,
    });
    assert_eq!(removals(&effects), [(9, true)]);
    let effects = session.agent(ended());
    assert_eq!(
        responses(&effects),
        [(3, Outcome::Stopped(StopReason::EndTurn))]
    );
}

#[test]
fn a_delivered_prompt_the_agent_keeps_stays_where_it_was_queued() {
    let (mut session, second, _) = second_asked_back();
    session.agent(AgentEvent::Recalled {
        id: second,
        recalled: false,
    });
    assert_eq!(
        queued(&session),
        [
            ("second".into(), Delivery::Next),
            ("third".into(), Delivery::Next),
        ]
    );
}

#[test]
fn a_delivered_prompt_changed_to_later_waits_behind_the_later_prompts_sent_before_it() {
    let (mut session, _) = running(session().with_delivering(TAKES_IN), &["held"]);
    let effects = session.prompt(RequestId(3), delivered_as("next", Delivery::Next));
    let (next, _, _) = delivered(&effects)[0].clone();
    session.deliver(RequestId(9), &next, Delivery::Later);
    session.agent(AgentEvent::Recalled {
        id: next,
        recalled: true,
    });
    assert_eq!(
        queued(&session),
        [
            ("held".into(), Delivery::Later),
            ("next".into(), Delivery::Later),
        ]
    );
}

#[test]
fn a_kept_prompt_the_agent_takes_ahead_of_the_one_after_it_is_its_turn() {
    let (mut session, second, _) = second_asked_back();
    session.agent(ended());
    session.agent(AgentEvent::Recalled {
        id: second.clone(),
        recalled: false,
    });

    session.agent(AgentEvent::Taken { id: second });
    let effects = session.agent(ended());
    assert_eq!(
        responses(&effects),
        [(2, Outcome::Stopped(StopReason::EndTurn))]
    );
}

#[cfg(feature = "v2")]
fn message_time() -> agent_client_protocol::v2::schema::SessionUpdate {
    serde_json::from_value(serde_json::json!({
        "sessionUpdate": "user_message", "messageId": "m1",
        "_meta": { "acpAdapter": { "at": 1 } },
    }))
    .unwrap()
}

#[cfg(feature = "v2")]
#[test]
fn an_update_only_v2_carries_is_told_a_v2_client() {
    let mut live = Session::new(
        SessionId::new("s"),
        ClientView {
            protocol: Protocol::V2,
            ..ClientView::default()
        },
    );
    let effects = live.agent(AgentEvent::V2Update {
        session: SessionId::new("s"),
        update: message_time(),
    });
    assert_eq!(
        effects,
        [Effect::V2Update {
            session: SessionId::new("s"),
            update: message_time(),
        }]
    );
}

#[cfg(feature = "v2")]
#[test]
fn an_update_only_v2_carries_is_not_told_a_v1_client() {
    let effects = session().agent(AgentEvent::V2Update {
        session: SessionId::new("s"),
        update: message_time(),
    });
    assert_eq!(effects, []);
}

/// A session whose client offers the prompts the agent suggests.
#[cfg(feature = "prompt-suggestions")]
fn suggesting() -> Session {
    Session::new(
        SessionId::new("s"),
        ClientView {
            prompt_suggestions: true,
            ..ClientView::default()
        },
    )
}

#[cfg(feature = "prompt-suggestions")]
fn suggested(prompt: &str) -> AgentEvent {
    AgentEvent::Suggested {
        prompt: text(prompt),
    }
}

/// The suggestion lists the effects tell, each by its prompts' text.
#[cfg(feature = "prompt-suggestions")]
fn suggestions(effects: &[Effect]) -> Vec<Vec<String>> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Update {
                update: SessionUpdate::PromptSuggestionsUpdate(update),
                ..
            } => Some(
                update
                    .suggestions
                    .iter()
                    .map(|suggestion| match &suggestion.prompt[..] {
                        [ContentBlock::Text(text)] => text.text.clone(),
                        other => panic!("one text block: {other:?}"),
                    })
                    .collect(),
            ),
            _ => None,
        })
        .collect()
}

/// `session` after one turn ran and ended.
#[cfg(feature = "prompt-suggestions")]
fn after_a_turn(mut session: Session) -> Session {
    let first = session.prompt(RequestId(1), submit("hi"));
    let (id, _) = sent(&first)[0].clone();
    session.agent(AgentEvent::Taken { id });
    session.agent(ended());
    session
}

#[cfg(feature = "prompt-suggestions")]
#[test]
fn a_suggestion_after_a_turn_ends_is_offered_to_a_client_that_takes_them() {
    let mut session = after_a_turn(suggesting());
    let effects = session.agent(suggested("run the tests"));
    assert_eq!(suggestions(&effects), [["run the tests"]]);
}

#[cfg(feature = "prompt-suggestions")]
#[test]
fn a_suggestion_is_not_told_a_client_that_did_not_ask_for_them() {
    let mut session = after_a_turn(session());
    let effects = session.agent(suggested("run the tests"));
    assert_eq!(effects, []);
}

#[cfg(feature = "prompt-suggestions")]
#[test]
fn the_next_prompt_withdraws_the_suggestion() {
    let mut session = after_a_turn(suggesting());
    session.agent(suggested("run the tests"));
    let effects = session.prompt(RequestId(2), submit("something else"));
    assert_eq!(suggestions(&effects), [Vec::<String>::new()]);
    let withdrawn = effects
        .iter()
        .position(|effect| matches!(effect, Effect::Update { .. }))
        .unwrap();
    let prompted = effects
        .iter()
        .position(|effect| matches!(effect, Effect::Agent(AgentCommand::Prompt { .. })))
        .unwrap();
    assert!(withdrawn < prompted, "withdrawn before the turn starts");
}

#[cfg(feature = "prompt-suggestions")]
#[test]
fn a_prompt_withdraws_nothing_when_no_suggestion_is_offered() {
    let mut session = after_a_turn(suggesting());
    let effects = session.prompt(RequestId(2), submit("next"));
    assert_eq!(suggestions(&effects), Vec::<Vec<String>>::new());
}

#[cfg(feature = "prompt-suggestions")]
#[test]
fn a_suggestion_that_comes_after_the_next_prompt_is_dropped() {
    let mut session = after_a_turn(suggesting());
    session.prompt(RequestId(2), submit("next"));
    let effects = session.agent(suggested("run the tests"));
    assert_eq!(effects, []);
}

#[cfg(feature = "prompt-suggestions")]
#[test]
fn a_suggestion_that_comes_while_a_prompt_waits_is_dropped() {
    let mut session = suggesting();
    let first = session.prompt(RequestId(1), submit("hi"));
    let (id, _) = sent(&first)[0].clone();
    session.agent(AgentEvent::Taken { id });
    session.prompt(RequestId(2), submit("held"));
    let ended = session.agent(ended());
    assert_eq!(sent(&ended).len(), 1, "the held prompt runs next");
    let effects = session.agent(suggested("run the tests"));
    assert_eq!(effects, []);
}

#[cfg(feature = "prompt-suggestions")]
#[test]
fn a_suggestion_that_comes_after_a_cancel_is_dropped_until_the_next_turn() {
    let mut session = suggesting();
    let first = session.prompt(RequestId(1), submit("hi"));
    let (id, _) = sent(&first)[0].clone();
    session.agent(AgentEvent::Taken { id });
    session.cancel();
    session.agent(ended());
    assert_eq!(
        suggestions(&session.agent(suggested("run the tests"))),
        Vec::<Vec<String>>::new(),
        "the turn was cancelled"
    );
    let mut session = after_a_turn(session);
    assert_eq!(
        suggestions(&session.agent(suggested("run the tests"))),
        [["run the tests"]],
        "the next turn suggests again"
    );
}

#[cfg(feature = "prompt-suggestions")]
#[test]
fn cancelling_withdraws_the_suggestion() {
    let mut session = after_a_turn(suggesting());
    session.agent(suggested("run the tests"));
    let effects = session.cancel();
    assert_eq!(suggestions(&effects), [Vec::<String>::new()]);
    assert_eq!(
        suggestions(&session.cancel()),
        Vec::<Vec<String>>::new(),
        "withdrawn once"
    );
}

// A prompt's context goes to the agent with the prompt, wherever the prompt
// waits first, and is never the user's message.

fn with_context(prompt: &str, context: &[&str]) -> Submit {
    Submit {
        context: context.iter().map(|item| item.to_string()).collect(),
        ..submit(prompt)
    }
}

/// The context each prompt the effects send or deliver to the agent carries.
fn contexts(effects: &[Effect]) -> Vec<Vec<String>> {
    commands(effects)
        .into_iter()
        .filter_map(|command| match command {
            AgentCommand::Prompt { context, .. } | AgentCommand::Deliver { context, .. } => {
                Some(context)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_prompt_s_context_goes_to_the_agent_with_it_apart_from_its_content() {
    let mut session = session();
    let effects = session.prompt(RequestId(1), with_context("hi", &["Plan first."]));
    assert_eq!(sent(&effects).len(), 1);
    assert_eq!(sent(&effects)[0].1, "hi");
    assert_eq!(contexts(&effects), [vec!["Plan first.".to_string()]]);
}

#[test]
fn a_held_prompt_takes_its_context_to_the_agent_when_it_runs() {
    let (mut session, _) = running(session(), &[]);
    session.prompt(RequestId(2), with_context("second", &["Plan first."]));
    assert_eq!(queued(&session), [("second".into(), Delivery::Later)]);
    let effects = session.agent(ended());
    assert_eq!(sent(&effects)[0].1, "second");
    assert_eq!(contexts(&effects), [vec!["Plan first.".to_string()]]);
}

#[test]
fn a_prompt_delivered_into_a_turn_takes_its_context() {
    let (mut session, _) = running(session().with_delivering(TAKES_IN), &[]);
    let effects = session.prompt(
        RequestId(2),
        Submit {
            delivery: Delivery::Next,
            ..with_context("second", &["Plan first."])
        },
    );
    assert_eq!(delivered(&effects)[0].1, "second");
    assert_eq!(contexts(&effects), [vec!["Plan first.".to_string()]]);
}

#[test]
fn a_prompt_given_back_and_run_later_keeps_its_context() {
    let (mut session, _) = running(session().with_delivering(TAKES_IN), &[]);
    let given = session.prompt(
        RequestId(2),
        Submit {
            delivery: Delivery::Next,
            ..with_context("second", &["Plan first."])
        },
    );
    let (id, _, _) = delivered(&given)[0].clone();
    session.deliver(RequestId(3), &id, Delivery::Later);
    session.agent(AgentEvent::Recalled { id, recalled: true });
    let effects = session.agent(ended());
    assert_eq!(sent(&effects)[0].1, "second");
    assert_eq!(contexts(&effects), [vec!["Plan first.".to_string()]]);
}

#[test]
fn v2_a_prompt_s_context_is_not_in_the_user_s_message() {
    let mut session = v2();
    let effects = session.prompt(RequestId(1), with_context("hi", &["Plan first."]));
    let (id, _) = sent(&effects)[0].clone();
    let taken = session.agent(AgentEvent::Taken { id: id.clone() });
    assert!(taken.contains(&Effect::Inserted {
        id,
        prompt: text("hi")
    }));
}

#[cfg(feature = "v2")]
#[test]
fn cancel_between_turns_stops_the_work_the_agent_runs_but_cannot_name() {
    for (work, stops) in [
        (Some(vec![unreported_work("native_running")]), true),
        (Some(vec![unreported_work("uncertain")]), true),
        (
            Some(vec![named_work(), unreported_work("native_running")]),
            true,
        ),
        (Some(vec![named_work()]), false),
        (Some(Vec::new()), false),
        (None, false),
    ] {
        let mut session = session();
        session.agent(AgentEvent::Background { work: work.clone() });
        let expected: &[AgentCommand] = if stops {
            &[AgentCommand::Interrupt]
        } else {
            &[]
        };
        assert_eq!(commands(&session.cancel()), expected, "{work:?}");
    }
}

#[cfg(feature = "v2")]
#[test]
fn a_prompt_after_a_cancel_between_turns_runs_and_ends_as_any_other() {
    let mut session = session();
    session.agent(AgentEvent::Background {
        work: Some(vec![unreported_work("native_running")]),
    });
    session.cancel();
    session.prompt(RequestId(1), submit("next"));
    assert_eq!(
        responses(&session.agent(ended())),
        [(1, Outcome::Stopped(StopReason::EndTurn))]
    );
}

#[cfg(feature = "v2")]
fn named_work() -> agent_client_protocol::v2::schema::BackgroundWork {
    use agent_client_protocol::v2::schema::{BackgroundTerminal, BackgroundWork};
    BackgroundWork::Terminal(BackgroundTerminal::new("shell".to_string()))
}

fn thought_of(tokens: u64) -> Option<Doing> {
    Some(Doing::Thinking {
        started_at: 10,
        tokens: Some(tokens),
    })
}

/// What the effects tell the client the agent is at.
fn told_doing(effects: &[Effect]) -> Vec<Option<Doing>> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Doing(doing) => Some(doing.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn what_the_agent_is_at_is_told_when_it_changes_and_its_end_once() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    for (doing, told) in [
        (None, vec![]),
        (thought_of(50), vec![thought_of(50)]),
        (thought_of(50), vec![]),
        (thought_of(200), vec![thought_of(200)]),
        (None, vec![None]),
        (None, vec![]),
    ] {
        assert_eq!(told_doing(&session.agent(AgentEvent::Doing(doing))), told);
    }
}

#[test]
fn a_turn_that_ends_however_it_ends_leaves_the_agent_at_nothing() {
    for ending in [
        AgentEvent::TurnEnded {
            stop: StopReason::EndTurn,
        },
        AgentEvent::TurnFailed { error: "no".into() },
        AgentEvent::SignInRequired { error: "no".into() },
        AgentEvent::Exited,
    ] {
        let mut session = session();
        session.prompt(RequestId(1), submit("first"));
        session.agent(AgentEvent::Doing(thought_of(50)));
        let effects = session.agent(ending.clone());
        assert_eq!(told_doing(&effects), [None], "{ending:?}");
        assert!(
            matches!(effects[0], Effect::Doing(None)),
            "before the turn is told ended: {ending:?}"
        );
        assert!(told_doing(&session.agent(AgentEvent::Doing(None))).is_empty());
    }
}

#[test]
fn a_cancelled_turn_is_at_nothing_at_once_whatever_the_agent_still_says() {
    let mut session = session();
    session.prompt(RequestId(1), submit("first"));
    session.agent(AgentEvent::Doing(thought_of(50)));
    assert_eq!(told_doing(&session.cancel()), [None]);
    assert!(told_doing(&session.agent(AgentEvent::Doing(thought_of(200)))).is_empty());
    let ended = session.agent(AgentEvent::TurnEnded {
        stop: StopReason::EndTurn,
    });
    assert!(told_doing(&ended).is_empty());
    session.prompt(RequestId(2), submit("second"));
    assert_eq!(
        told_doing(&session.agent(AgentEvent::Doing(thought_of(50)))),
        [thought_of(50)],
        "the next turn tells again"
    );
}
