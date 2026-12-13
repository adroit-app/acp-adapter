//! The shared session's invariants with Codex's translation behind it,
//! against a simulated app server, under seeded random interleavings of what
//! a client asks and what the app server does, so that a failure
//! reproduces.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use acp_adapter::acp::v1::schema::{ContentBlock, SessionId};
use acp_adapter::adapter::{
    AgentCommand, AgentEvent, Answer, AskId, ClientView, Delivering, Delivery, Effect, PromptId,
    Protocol, RequestId, Session, Submit,
};
use acp_adapter::codex::translate::{Codex, Start};
use serde_json::{Value, json};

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

/// An app server that runs one turn at a time, as Codex's does.
#[derive(Default)]
struct Server {
    /// Requests the translation sent, not answered yet.
    pending: VecDeque<Value>,
    /// The turn running, and whether its turn/started was told.
    turn: Option<String>,
    turns: u64,
    /// Approvals asked and not answered, by request id.
    approvals: HashSet<String>,
    asked: u64,
    /// How often each approval was answered.
    answered: HashMap<String, u32>,
}

impl Server {
    fn receive(&mut self, messages: Vec<Value>) {
        for message in messages {
            if message.get("method").is_some() {
                if message.get("id").is_some() {
                    self.pending.push_back(message);
                }
            } else if let Some(id) = message["id"].as_str() {
                assert!(
                    self.approvals.remove(id),
                    "approval {id} answered but not open"
                );
                *self.answered.entry(id.to_string()).or_default() += 1;
            }
        }
    }

    fn turn_completed(&mut self, status: &str) -> Vec<Value> {
        let Some(turn) = self.turn.take() else {
            return Vec::new();
        };
        let mut told: Vec<Value> = self
            .approvals
            .drain()
            .map(|id| json!({ "method": "serverRequest/resolved", "params": { "threadId": "thr-1", "requestId": id } }))
            .collect();
        told.push(json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": turn, "status": status } } }));
        told
    }

    /// Answers the oldest request.
    fn answer(&mut self) -> Vec<Value> {
        let Some(request) = self.pending.pop_front() else {
            return Vec::new();
        };
        let id = request["id"].clone();
        match request["method"].as_str() {
            Some("turn/start") => {
                if self.turn.is_some() {
                    return vec![
                        json!({ "id": id, "error": { "code": -32600, "message": "a turn is running" } }),
                    ];
                }
                self.turns += 1;
                let turn = format!("turn-{}", self.turns);
                self.turn = Some(turn.clone());
                vec![
                    json!({ "id": id, "result": { "turn": { "id": turn, "status": "inProgress" } } }),
                    json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": turn } } }),
                ]
            }
            Some("turn/steer") => {
                let running = self.turn.clone();
                // Every third turn refuses to be steered, as one Codex cannot
                // steer does.
                match running {
                    Some(turn)
                        if request["params"]["expectedTurnId"] == turn.as_str()
                            && !self.turns.is_multiple_of(3) =>
                    {
                        vec![
                            json!({ "id": id, "result": { "turnId": turn } }),
                            json!({ "method": "item/started", "params": { "threadId": "thr-1", "turnId": turn,
                                "item": { "type": "userMessage", "id": format!("u-{id}"), "clientId": request["params"]["clientUserMessageId"], "content": [] } } }),
                        ]
                    }
                    _ => vec![
                        json!({ "id": id, "error": { "code": -32600, "message": "not steerable" } }),
                    ],
                }
            }
            Some("turn/interrupt") => {
                let mut told = vec![json!({ "id": id, "result": {} })];
                if self.turn.as_deref() == request["params"]["turnId"].as_str() {
                    told.extend(self.turn_completed("interrupted"));
                }
                told
            }
            _ => vec![json!({ "id": id, "result": { "data": [] } })],
        }
    }
}

#[derive(Default)]
struct Ledger {
    requests: u64,
    answered: HashMap<u64, u32>,
    taken: HashSet<PromptId>,
    in_flight: Option<PromptId>,
    /// Prompts delivered to the turn in flight that Codex has not taken,
    /// which run as the next turns.
    handed: VecDeque<PromptId>,
    /// Prompts Codex took into a running turn, and those delivered that ran
    /// as the next turn instead.
    steered: u32,
    ran_next: u32,
    turns_started: u32,
    turns_ended: u32,
    asks: Vec<AskId>,
}

/// The session and the translation, wired as the adapter wires them.
struct Rig {
    session: Session,
    codex: Codex,
    server: Server,
    ledger: Ledger,
}

impl Rig {
    fn effects(&mut self, effects: Vec<Effect>) {
        let mut queue: VecDeque<Effect> = effects.into();
        while let Some(effect) = queue.pop_front() {
            match effect {
                Effect::Respond { request, .. } => {
                    *self.ledger.answered.entry(request.0).or_default() += 1;
                }
                Effect::Agent(command) => {
                    match &command {
                        AgentCommand::Prompt { id, .. } => {
                            assert!(
                                !self.ledger.taken.contains(id),
                                "prompt {id} ran again after it was taken"
                            );
                            assert!(
                                self.ledger.in_flight.is_none(),
                                "{id} was sent while a turn ran"
                            );
                            self.ledger.in_flight = Some(id.clone());
                            self.ledger.turns_started += 1;
                        }
                        AgentCommand::Deliver { id, .. } => {
                            assert!(
                                !self.ledger.taken.contains(id),
                                "prompt {id} was delivered again after it was taken"
                            );
                            assert!(
                                self.ledger
                                    .in_flight
                                    .as_ref()
                                    .is_some_and(|running| self.ledger.taken.contains(running)),
                                "{id} delivered to a turn Codex had not taken"
                            );
                            self.ledger.handed.push_back(id.clone());
                        }
                        AgentCommand::Withdraw { ids } => {
                            self.ledger.handed.retain(|handed| !ids.contains(handed));
                        }
                        _ => {}
                    }
                    let step = self.codex.command(command);
                    self.server.receive(step.send);
                    for event in step.events {
                        queue.extend(self.event(event));
                    }
                }
                Effect::Ask { ask, .. } => self.ledger.asks.push(ask),
                _ => {}
            }
        }
    }

    fn event(&mut self, event: AgentEvent) -> Vec<Effect> {
        match &event {
            AgentEvent::Taken { id } => {
                assert!(self.ledger.taken.insert(id.clone()), "{id} taken twice");
                if let Some(at) = self.ledger.handed.iter().position(|handed| handed == id) {
                    self.ledger.handed.remove(at);
                    self.ledger.steered += 1;
                }
            }
            AgentEvent::TurnEnded { .. }
            | AgentEvent::TurnFailed { .. }
            | AgentEvent::SignInRequired { .. }
            | AgentEvent::Exited => {
                if self.ledger.in_flight.take().is_some() {
                    self.ledger.turns_ended += 1;
                }
                self.ledger.asks.clear();
                // A prompt delivered to the turn and not taken runs next.
                if let Some(next) = self.ledger.handed.pop_front() {
                    self.ledger.in_flight = Some(next);
                    self.ledger.turns_started += 1;
                    self.ledger.ran_next += 1;
                }
            }
            _ => {}
        }
        self.session.agent(event)
    }

    fn server_says(&mut self, messages: Vec<Value>) {
        for message in messages {
            let step = self.codex.message(&message);
            self.server.receive(step.send);
            for event in step.events {
                let effects = self.event(event);
                self.effects(effects);
            }
        }
    }
}

fn rig() -> Rig {
    let mut codex = Codex::new(Start {
        cwd: PathBuf::from("/work"),
        ..Start::default()
    });
    codex.begin();
    codex.message(&json!({ "id": 1, "result": {} }));
    codex.message(&json!({ "id": 2, "result": { "thread": { "id": "thr-1" } } }));
    codex.message(&json!({ "id": 3, "result": { "data": [] } }));
    Rig {
        session: Session::new(
            SessionId::new("thr-1"),
            ClientView {
                subagents: true,
                compaction: true,
                protocol: Protocol::V2,
                ..ClientView::default()
            },
        )
        .with_delivering(Delivering {
            now: Delivery::Next,
            next: Delivery::Next,
            recall: false,
        }),
        codex,
        server: Server::default(),
        ledger: Ledger::default(),
    }
}

fn run(seed: u64, steps: usize) -> (u32, usize, u32, u32) {
    let mut rng = Lcg(seed);
    let mut rig = rig();
    for _ in 0..steps {
        match rng.next(10) {
            0..=2 => {
                let request = rig.ledger.requests;
                rig.ledger.requests += 1;
                let key = (rng.next(2) == 0).then(|| format!("k{}", rng.next(4)));
                let effects = rig.session.prompt(
                    RequestId(request),
                    Submit {
                        prompt: vec![ContentBlock::from(format!("prompt {request}"))],
                        key,
                        delivery: match rng.next(3) {
                            0 => Delivery::Now,
                            1 => Delivery::Next,
                            _ => Delivery::Later,
                        },
                        context: Vec::new(),
                    },
                );
                rig.effects(effects);
            }
            3 => {
                let effects = rig.session.cancel();
                rig.effects(effects);
            }
            4 => {
                if let Some(held) = rig.session.held().first() {
                    let id = held.id.clone();
                    let request = RequestId(1_000_000 + rig.ledger.requests);
                    let effects = if rng.next(2) == 0 {
                        rig.session.remove(request, &id)
                    } else {
                        rig.session.deliver(request, &id, Delivery::Next)
                    };
                    rig.effects(effects);
                }
            }
            5 | 6 => {
                let told = rig.server.answer();
                rig.server_says(told);
            }
            7 => {
                // The running turn asks to run a command.
                if let Some(turn) = rig.server.turn.clone() {
                    rig.server.asked += 1;
                    let id = format!("srv-{}", rig.server.asked);
                    rig.server.approvals.insert(id.clone());
                    rig.server_says(vec![json!({ "id": id, "method": "item/commandExecution/requestApproval",
                        "params": { "threadId": "thr-1", "turnId": turn, "itemId": "call", "startedAtMs": 1, "command": "ls" } })]);
                }
            }
            8 => {
                if !rig.ledger.asks.is_empty() {
                    let ask = rig
                        .ledger
                        .asks
                        .remove(rng.next(rig.ledger.asks.len() as u64) as usize);
                    let effects = rig.session.answered(
                        ask,
                        Answer::Selected {
                            option: "allow".into(),
                        },
                    );
                    rig.effects(effects);
                }
            }
            _ => {
                // The turn finishes once nothing waits on the user.
                if rig.server.approvals.is_empty() {
                    let told = rig.server.turn_completed("completed");
                    rig.server_says(told);
                }
            }
        }
    }
    // Drain: cancel, and let the server answer everything.
    let effects = rig.session.cancel();
    rig.effects(effects);
    for _ in 0..1000 {
        if rig.server.pending.is_empty() && rig.server.turn.is_none() && !rig.session.busy() {
            break;
        }
        let mut told = rig.server.answer();
        if told.is_empty() {
            told = rig.server.turn_completed("interrupted");
        }
        rig.server_says(told);
    }
    assert!(!rig.session.busy(), "seed {seed}: the session ends idle");
    assert_eq!(
        rig.ledger.turns_started, rig.ledger.turns_ended,
        "seed {seed}: every turn started ends"
    );
    for request in 0..rig.ledger.requests {
        assert_eq!(
            rig.ledger.answered.get(&request).copied(),
            Some(1),
            "seed {seed}: request {request} is answered exactly once"
        );
    }
    for (approval, count) in &rig.server.answered {
        assert_eq!(*count, 1, "seed {seed}: approval {approval} answered once");
    }
    assert!(
        rig.server.approvals.is_empty(),
        "seed {seed}: every approval is answered or settled"
    );
    (
        rig.ledger.turns_started,
        rig.server.answered.len(),
        rig.ledger.steered,
        rig.ledger.ran_next,
    )
}

#[test]
fn every_request_is_answered_once_every_turn_ends_and_every_approval_closes_with_codex() {
    let (mut turns, mut approvals, mut steered, mut ran_next) = (0, 0, 0, 0);
    for seed in 0..300 {
        let (ran, answered, joined, next) = run(seed, 200);
        turns += ran;
        approvals += answered;
        steered += joined;
        ran_next += next;
    }
    // The runs exercised what they claim to.
    assert!(turns > 1000, "{turns} turns");
    assert!(approvals > 100, "{approvals} approvals answered");
    assert!(steered > 100, "{steered} prompts steered into a turn");
    assert!(
        ran_next > 100,
        "{ran_next} delivered prompts ran as the next turn"
    );
}
