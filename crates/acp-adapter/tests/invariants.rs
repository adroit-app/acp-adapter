//! Invariants of a session under arbitrary interleavings of what a client
//! asks and what an agent does, driven by a seeded generator so that a
//! failure reproduces.

use std::collections::{HashMap, HashSet, VecDeque};

use acp_adapter::acp::v1::schema::{
    ContentBlock, PermissionOption, PermissionOptionKind, SessionId, StopReason, ToolCallUpdate,
    ToolCallUpdateFields,
};
use acp_adapter::adapter::{
    Activity, AgentCommand, AgentEvent, Answer, AskId, ClientView, Effect, PromptId, Protocol,
    Question, RequestId, Session, Submit,
};

/// A small deterministic generator, so the runs need no dependency and
/// repeat exactly.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % below
    }
}

#[derive(Default)]
struct Ledger {
    requests: u64,
    /// How often each request was answered.
    answered: HashMap<u64, u32>,
    /// The prompts the agent took; none of them is sent again.
    taken: HashSet<PromptId>,
    /// Asks the client was asked and the agent not yet answered.
    open_asks: HashSet<AskId>,
    /// How often the agent was answered each ask.
    closed_asks: HashMap<AskId, u32>,
    /// Asks whose request to the client is open: neither answered by the
    /// client nor withdrawn.
    on_client: HashSet<AskId>,
    in_flight: Option<PromptId>,
    /// Prompts handed to the agent during the turn in flight that it has not
    /// taken; it runs them, in order, after that turn.
    handed: VecDeque<PromptId>,
    /// Whether the agent last said it would take prompts into its turn.
    receptive: bool,
    turns_started: u32,
    turns_ended: u32,
    /// v2: whether the session said its foreground work runs.
    foreground: bool,
    idles: u32,
}

impl Ledger {
    fn take(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Respond { request, .. } => {
                    *self.answered.entry(request.0).or_default() += 1;
                }
                Effect::Agent(AgentCommand::Prompt { id, .. }) => {
                    assert!(
                        !self.taken.contains(&id),
                        "prompt {id} ran again after the agent took it"
                    );
                    match &self.in_flight {
                        Some(running) => {
                            assert!(
                                self.receptive && self.taken.contains(running),
                                "a prompt was sent while another turn ran"
                            );
                            self.handed.push_back(id);
                        }
                        None => {
                            self.in_flight = Some(id);
                            self.turns_started += 1;
                        }
                    }
                }
                Effect::Agent(AgentCommand::Withdraw { ids }) => {
                    for id in ids {
                        let at = self.handed.iter().position(|handed| *handed == id);
                        assert!(at.is_some(), "{id} was withdrawn but never handed over");
                        self.handed.remove(at.unwrap());
                    }
                }
                Effect::Agent(AgentCommand::Answer { ask, .. }) => {
                    self.open_asks.remove(&ask);
                    *self.closed_asks.entry(ask).or_default() += 1;
                }
                Effect::Ask { ask, .. } => {
                    assert!(self.open_asks.insert(ask.clone()), "an ask was asked twice");
                    self.on_client.insert(ask);
                }
                Effect::Withdraw { ask } => {
                    assert!(
                        self.on_client.remove(&ask),
                        "ask {ask} was withdrawn while not open on the client"
                    );
                }
                Effect::Agent(AgentCommand::Interrupt | AgentCommand::SetConfigOption { .. })
                | Effect::Configured { .. }
                | Effect::Update { .. }
                | Effect::QueueChanged
                | Effect::UsageLimits(_)
                | Effect::Inserted { .. } => {}
                Effect::State(Activity::Idle(_)) => {
                    assert!(self.foreground, "idle without running");
                    self.foreground = false;
                    self.idles += 1;
                }
                Effect::State(_) => self.foreground = true,
                #[cfg(feature = "v2")]
                Effect::Background => {}
            }
        }
    }

    /// The turn in flight is over, and with it what it asked. The agent runs
    /// what it was handed next, unless it exited and lost it.
    fn ended(&mut self, exited: bool) {
        if self.in_flight.take().is_some() {
            self.turns_ended += 1;
        }
        self.open_asks.clear();
        self.receptive = false;
        if exited {
            self.handed.clear();
        } else if let Some(next) = self.handed.pop_front() {
            self.in_flight = Some(next);
            self.turns_started += 1;
        }
    }
}

fn question() -> Question {
    Question::Permission {
        session: SessionId::new("s"),
        tool_call: ToolCallUpdate::new("t", ToolCallUpdateFields::new()),
        options: vec![
            PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
            PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
        ],
        rule: None,
    }
}

fn run(seed: u64, steps: usize, protocol: Protocol) {
    let mut rng = Lcg(seed);
    let mut session = Session::new(
        SessionId::new("s"),
        ClientView {
            subagents: true,
            compaction: true,
            protocol,
        },
    );
    let mut ledger = Ledger::default();
    let mut asks = 0u64;
    for _ in 0..steps {
        let effects = match rng.next(11) {
            0..=2 => {
                let request = ledger.requests;
                ledger.requests += 1;
                // Keys repeat often, so resends are common.
                let key = (rng.next(2) == 0).then(|| format!("k{}", rng.next(4)));
                let text = match &key {
                    Some(key) => format!("prompt for {key}"),
                    None => format!("prompt {request}"),
                };
                session.prompt(
                    RequestId(request),
                    Submit {
                        prompt: vec![ContentBlock::from(text)],
                        key,
                        steer: rng.next(6) == 0,
                    },
                )
            }
            3 => session.cancel(),
            4 => match session.held().first() {
                Some(held) => session.withdraw(&held.id.clone()).unwrap_or_default(),
                None => Vec::new(),
            },
            5 => match ledger.in_flight.clone() {
                // The agent asks only while its turn runs.
                Some(_) => {
                    asks += 1;
                    session.agent(AgentEvent::Asked {
                        ask: AskId(format!("a{asks}")),
                        question: question(),
                    })
                }
                None => Vec::new(),
            },
            6 => match ledger.open_asks.iter().next().cloned() {
                // Now and then the agent settles the ask itself.
                Some(ask) if rng.next(4) == 0 => {
                    ledger.open_asks.remove(&ask);
                    session.agent(AgentEvent::Withdrawn { ask })
                }
                Some(ask) => {
                    ledger.on_client.remove(&ask);
                    session.answered(
                        ask,
                        Answer::Selected {
                            option: "allow".into(),
                        },
                    )
                }
                None => Vec::new(),
            },
            7 => match ledger.in_flight.clone() {
                Some(running) if ledger.taken.contains(&running) && !ledger.handed.is_empty() => {
                    let id = ledger.handed.pop_front().unwrap();
                    ledger.taken.insert(id.clone());
                    session.agent(AgentEvent::Taken { id })
                }
                Some(id) => {
                    ledger.taken.insert(id.clone());
                    session.agent(AgentEvent::Taken { id })
                }
                None => Vec::new(),
            },
            8 => {
                ledger.ended(false);
                session.agent(AgentEvent::TurnEnded {
                    stop: StopReason::EndTurn,
                })
            }
            9 => {
                ledger.ended(true);
                session.agent(AgentEvent::Exited)
            }
            _ => {
                let open = rng.next(2) == 0;
                if ledger.in_flight.is_some() {
                    ledger.receptive = open;
                }
                session.agent(AgentEvent::Receptive(open))
            }
        };
        ledger.take(effects);
    }
    // Drain: cancel and end whatever runs, until the session is idle.
    let effects = session.cancel();
    ledger.take(effects);
    while session.busy() {
        ledger.ended(false);
        let effects = session.agent(AgentEvent::TurnEnded {
            stop: StopReason::EndTurn,
        });
        ledger.take(effects);
    }

    assert_eq!(
        ledger.turns_started, ledger.turns_ended,
        "seed {seed}: every turn started ends"
    );
    for request in 0..ledger.requests {
        assert_eq!(
            ledger.answered.get(&request).copied(),
            Some(1),
            "seed {seed}: request {request} is answered exactly once"
        );
    }
    for (ask, count) in &ledger.closed_asks {
        assert_eq!(*count, 1, "seed {seed}: ask {ask} was answered once");
    }
    assert!(ledger.open_asks.is_empty(), "seed {seed}: every ask closes");
    assert!(
        ledger.on_client.is_empty(),
        "seed {seed}: every request to the client is answered or withdrawn"
    );
    assert!(session.held().is_empty());
    if protocol == Protocol::V2 {
        assert!(!ledger.foreground, "seed {seed}: the session ends idle");
        assert_eq!(
            ledger.idles, ledger.turns_ended,
            "seed {seed}: every turn ends in one idle"
        );
    }
}

#[test]
fn every_turn_ends_every_request_is_answered_once_and_no_taken_prompt_runs_again() {
    for seed in 0..500 {
        run(seed, 200, Protocol::V1);
        run(seed, 200, Protocol::V2);
    }
}
