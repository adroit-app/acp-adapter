//! Invariants of a session under arbitrary interleavings of what a client
//! asks and what an agent does, driven by a seeded generator so that a
//! failure reproduces.

use std::collections::{HashMap, HashSet, VecDeque};

use acp_adapter::acp::v1::schema::{
    ContentBlock, PermissionOption, PermissionOptionKind, SessionId, StopReason, ToolCallUpdate,
    ToolCallUpdateFields,
};
use acp_adapter::adapter::{
    Activity, AgentCommand, AgentEvent, Answer, AskId, ClientView, Delivering, Delivery, Doing,
    Effect, PromptId, Protocol, Question, RequestId, Session, Submit,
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
    /// How often each prompt request was answered.
    answered: HashMap<u64, u32>,
    /// How often each queue request (remove, deliver) was answered.
    queue_answered: HashMap<u64, u32>,
    queue_requests: Vec<u64>,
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
    /// Prompts delivered to the agent during a turn that it has not taken
    /// in, in the order it runs them: `now` ones first, each in the order
    /// it was delivered.
    handed: VecDeque<(PromptId, Delivery, u64)>,
    /// How many prompts were delivered.
    deliveries: u64,
    /// Prompts the agent was asked to give back and has not answered for,
    /// and whether the client cancelled since: the agent gives those back.
    recalling: Vec<(PromptId, Delivery, u64, bool)>,
    turns_started: u32,
    turns_ended: u32,
    /// v2: whether the session said its foreground work runs.
    foreground: bool,
    /// What the client was last told the agent is at.
    doing: Option<Doing>,
    idles: u32,
}

impl Ledger {
    /// Queues `id` where the agent keeps it: one it kept when asked back
    /// stays where it was.
    fn place(&mut self, id: PromptId, delivery: Delivery, given: u64) {
        let now = delivery == Delivery::Now;
        let at = self
            .handed
            .iter()
            .position(|(_, handed, at)| {
                let handed_now = *handed == Delivery::Now;
                (now && !handed_now) || (now == handed_now && *at > given)
            })
            .unwrap_or(self.handed.len());
        self.handed.insert(at, (id, delivery, given));
    }

    /// Carries the effects out as an agent would; `cancelled` when the
    /// client cancelled, the one thing that may interrupt a turn.
    fn take(&mut self, effects: Vec<Effect>, cancelled: bool) {
        if cancelled {
            for (_, _, _, doomed) in &mut self.recalling {
                *doomed = true;
            }
        }
        for effect in effects {
            match effect {
                Effect::Respond { request, .. } => {
                    *self.answered.entry(request.0).or_default() += 1;
                }
                Effect::Removed { request, .. } | Effect::Redelivered { request, .. } => {
                    *self.queue_answered.entry(request.0).or_default() += 1;
                }
                Effect::Agent(AgentCommand::Prompt { id, .. }) => {
                    assert!(
                        !self.taken.contains(&id),
                        "prompt {id} ran again after the agent took it"
                    );
                    assert!(
                        self.in_flight.is_none(),
                        "a prompt was sent while another turn ran"
                    );
                    self.in_flight = Some(id);
                    self.turns_started += 1;
                }
                Effect::Agent(AgentCommand::Deliver { id, delivery, .. }) => {
                    assert!(
                        !self.taken.contains(&id),
                        "prompt {id} was delivered again after the agent took it"
                    );
                    assert_ne!(delivery, Delivery::Later, "a later prompt is held");
                    assert!(
                        self.in_flight
                            .as_ref()
                            .is_some_and(|running| self.taken.contains(running)),
                        "a prompt was delivered into a turn the agent had not taken"
                    );
                    self.deliveries += 1;
                    self.place(id, delivery, self.deliveries);
                }
                Effect::Agent(AgentCommand::Withdraw { ids }) => {
                    for id in ids {
                        let at = self.handed.iter().position(|(handed, _, _)| *handed == id);
                        assert!(at.is_some(), "{id} was withdrawn but never delivered");
                        let (id, delivery, given) = self.handed.remove(at.unwrap()).unwrap();
                        self.recalling.push((id, delivery, given, cancelled));
                    }
                }
                Effect::Agent(AgentCommand::Interrupt) => {
                    assert!(cancelled, "a turn was interrupted to deliver a prompt");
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
                Effect::Agent(
                    AgentCommand::SetConfigOption { .. }
                    | AgentCommand::ReadContext { .. }
                    | AgentCommand::Mcp { .. },
                )
                | Effect::Configured { .. }
                | Effect::Update { .. }
                | Effect::QueueChanged
                | Effect::UsageLimits(_)
                | Effect::ContextRead { .. }
                | Effect::McpAnswered { .. }
                | Effect::Inserted { .. } => {}
                Effect::Doing(doing) => {
                    assert_ne!(self.doing, doing, "the same was told twice");
                    self.doing = doing;
                }
                Effect::State(Activity::Idle(_)) => {
                    assert_eq!(self.doing, None, "idle, and still at something");
                    assert!(self.foreground, "idle without running");
                    self.foreground = false;
                    self.idles += 1;
                }
                Effect::State(_) => self.foreground = true,
                #[cfg(feature = "v2")]
                Effect::Background | Effect::V2Update { .. } => {}
                #[cfg(feature = "turn-usage")]
                Effect::TurnUsage(_) => {}
            }
        }
    }

    /// The agent runs the first prompt it was delivered, by itself, when no
    /// turn runs.
    fn run_next(&mut self) {
        if self.in_flight.is_none()
            && let Some((next, _, _)) = self.handed.pop_front()
        {
            self.in_flight = Some(next);
            self.turns_started += 1;
        }
    }

    /// The turn in flight is over, and with it what it asked. The agent runs
    /// what it was delivered next, unless it exited and lost it.
    fn ended(&mut self, exited: bool) {
        if self.in_flight.take().is_some() {
            self.turns_ended += 1;
        }
        self.open_asks.clear();
        if exited {
            self.handed.clear();
            self.recalling.clear();
        } else {
            self.run_next();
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

/// An agent that takes prompts into its turn and gives one back, as Claude
/// Code does.
const TAKES_IN: Delivering = Delivering {
    now: Delivery::Now,
    next: Delivery::Next,
    recall: true,
};

fn delivery(rng: &mut Lcg) -> Delivery {
    match rng.next(3) {
        0 => Delivery::Now,
        1 => Delivery::Next,
        _ => Delivery::Later,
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
            ..ClientView::default()
        },
    )
    .with_delivering(TAKES_IN);
    let mut ledger = Ledger::default();
    let mut asks = 0u64;
    for _ in 0..steps {
        let mut cancelled = false;
        let effects = match rng.next(14) {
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
                        delivery: delivery(&mut rng),
                        context: Vec::new(),
                    },
                )
            }
            3 => {
                cancelled = true;
                session.cancel()
            }
            4 => {
                let queued = session.held();
                match queued.get(rng.next(queued.len().max(1) as u64) as usize) {
                    Some(held) => {
                        let request = 1_000_000 + ledger.queue_requests.len() as u64;
                        ledger.queue_requests.push(request);
                        if rng.next(2) == 0 {
                            session.remove(RequestId(request), &held.id.clone())
                        } else {
                            session.deliver(
                                RequestId(request),
                                &held.id.clone(),
                                delivery(&mut rng),
                            )
                        }
                    }
                    None => Vec::new(),
                }
            }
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
                // A `next` prompt is taken into the turn at its next step; a
                // `now` one ends the turn there instead.
                Some(running)
                    if ledger.taken.contains(&running)
                        && ledger
                            .handed
                            .front()
                            .is_some_and(|(_, delivery, _)| *delivery == Delivery::Next) =>
                {
                    let (id, _, _) = ledger.handed.pop_front().unwrap();
                    ledger.taken.insert(id.clone());
                    session.agent(AgentEvent::Taken { id })
                }
                Some(id) if !ledger.taken.contains(&id) => {
                    ledger.taken.insert(id.clone());
                    session.agent(AgentEvent::Taken { id })
                }
                _ => Vec::new(),
            },
            8 | 9 => {
                ledger.ended(false);
                session.agent(AgentEvent::TurnEnded {
                    stop: StopReason::EndTurn,
                })
            }
            10 => {
                ledger.ended(true);
                session.agent(AgentEvent::Exited)
            }
            11 => match ledger.in_flight {
                Some(_) => session.agent(AgentEvent::Doing((rng.next(3) > 0).then(|| {
                    Doing::Thinking {
                        started_at: 0,
                        tokens: Some(rng.next(3)),
                    }
                }))),
                None => Vec::new(),
            },
            _ => match ledger.recalling.first().cloned() {
                Some((id, delivery, given, cancelled)) => {
                    ledger.recalling.remove(0);
                    let recalled = cancelled || rng.next(2) == 0;
                    if !recalled {
                        ledger.place(id.clone(), delivery, given);
                        ledger.run_next();
                    }
                    session.agent(AgentEvent::Recalled { id, recalled })
                }
                None => Vec::new(),
            },
        };
        ledger.take(effects, cancelled);
        assert!(
            session.busy() || ledger.doing.is_none(),
            "seed {seed}: no turn runs, and the agent is still at something"
        );
    }
    // Drain: answer what was asked back, cancel and end whatever runs, until
    // the session is idle.
    let effects = session.cancel();
    ledger.take(effects, true);
    loop {
        if let Some((id, _, _, _)) = ledger.recalling.pop() {
            let effects = session.agent(AgentEvent::Recalled { id, recalled: true });
            ledger.take(effects, false);
        } else if session.busy() {
            ledger.ended(false);
            let effects = session.agent(AgentEvent::TurnEnded {
                stop: StopReason::EndTurn,
            });
            ledger.take(effects, false);
        } else {
            break;
        }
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
    for request in &ledger.queue_requests {
        assert_eq!(
            ledger.queue_answered.get(request).copied(),
            Some(1),
            "seed {seed}: queue request {request} is answered exactly once"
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
