//! One ACP session's state, kept for the agent behind it: the prompts queued
//! while a turn runs, the turn in flight, the questions still open, and the
//! keys of prompts already taken.
//!
//! [`Session`] does no IO. It is told what the client asked and what the
//! agent did, and answers with the [`Effect`]s to carry out.

use std::collections::{HashMap, HashSet, VecDeque};

use agent_client_protocol::v1::schema::{
    ConfigOptionUpdate, ContentBlock, PermissionOptionKind, SessionConfigId, SessionConfigKind,
    SessionConfigOption, SessionConfigOptionValue, SessionConfigSelectOptions, SessionId,
    SessionInfoUpdate, SessionUpdate, StopReason,
};

#[cfg(feature = "prompt-suggestions")]
use agent_client_protocol::v1::schema::{PromptSuggestion, PromptSuggestionsUpdate};

use crate::adapter::agent::{
    AgentCommand, AgentEvent, Answer, AskId, ChangeId, Delivering, Delivery, Doing, PromptId,
    Question, ReadId,
};
use crate::context::ContextBreakdown;
use crate::mcp::{McpAnswer, McpAsk};
use crate::usage::AccountUsage;

/// The longest idempotency key a prompt may carry, as ACP v2 bounds it.
const KEY_LIMIT: usize = 255;

/// The namespace prompt ids are derived from keys in, so that the same key in
/// the same session always names the same prompt.
const PROMPT_NAMESPACE: uuid::Uuid = uuid::uuid!("5c1e5d0a-6a0b-4b8e-9a43-2f5f7e3d9b61");

/// A client request the session answers later, by the number the caller gave
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RequestId(pub u64);

/// What the client can be told, from the capabilities it advertised.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClientView {
    /// The client takes subagent sessions (`clientCapabilities.subagents`).
    pub subagents: bool,
    /// The client takes compactions (`clientCapabilities.session.compaction`).
    pub compaction: bool,
    /// The client offers the prompts the agent suggests
    /// (`clientCapabilities.session.promptSuggestions`). Only ever set with
    /// the `prompt-suggestions` feature.
    pub prompt_suggestions: bool,
    /// The ACP version the client speaks, which decides when a prompt is
    /// answered and whether foreground state is told.
    pub protocol: Protocol,
}

/// The ACP version a client speaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Protocol {
    /// A prompt is answered when its turn ends.
    #[default]
    V1,
    /// A prompt is answered when the agent takes it, and the session tells
    /// its foreground state ([`Effect::State`]).
    V2,
}

/// The session's foreground state, told to v2 clients.
#[derive(Clone, Debug, PartialEq)]
pub enum Activity {
    Running,
    /// The turn waits on the user's answer to a question.
    RequiresAction,
    /// No turn runs; how the last one ended.
    Idle(Ending),
}

/// How a turn ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Ending {
    Stopped(StopReason),
    Failed(String),
    /// It needed the user to sign the agent in.
    AuthRequired(String),
}

/// A prompt as the client submitted it.
#[derive(Clone, Debug, PartialEq)]
pub struct Submit {
    pub prompt: Vec<ContentBlock>,
    /// The client's key for this submission: a resend with the same key is
    /// the same prompt.
    pub key: Option<String>,
    /// How it reaches the agent if a turn runs when it comes.
    pub delivery: Delivery,
    /// Text the agent is given with it that is not the user's message.
    pub context: Vec<String>,
}

/// How a prompt request is answered.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Outcome {
    /// The prompt's turn ended, or the prompt was dropped before it ran
    /// ([`StopReason::Cancelled`]).
    Stopped(StopReason),
    /// The prompt's turn failed.
    Failed(String),
    /// The request was malformed; nothing ran.
    Invalid(String),
    /// The prompt's turn failed because the agent needs the user to sign in.
    AuthRequired(String),
    /// v2: the agent took the prompt as this message.
    Inserted(PromptId),
    /// v2: the prompt was dropped before the agent took it.
    Dropped,
}

/// What the caller carries out for the session.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Answer a prompt request.
    Respond {
        request: RequestId,
        outcome: Outcome,
    },
    /// Tell the client of an update.
    Update {
        session: SessionId,
        update: SessionUpdate,
    },
    /// v2: tell the client of an update only ACP v2 carries.
    #[cfg(feature = "v2")]
    V2Update {
        session: SessionId,
        update: agent_client_protocol::v2::schema::SessionUpdate,
    },
    /// v2: the tokens the turn in flight spent, for the update that tells
    /// it ended.
    #[cfg(feature = "turn-usage")]
    TurnUsage(agent_client_protocol::v2::schema::Usage),
    /// Ask the client a question the agent waits on.
    Ask { ask: AskId, question: Question },
    /// Withdraw a question asked of the client that nothing waits on any
    /// more; an answer it still gives is dropped.
    Withdraw { ask: AskId },
    /// Tell the agent.
    Agent(AgentCommand),
    /// The queued prompts changed; [`Session::held`] lists them.
    QueueChanged,
    /// Answer a request to remove a queued prompt ([`Session::remove`]).
    Removed { request: RequestId, removed: bool },
    /// Answer a request to change a queued prompt's delivery
    /// ([`Session::deliver`]).
    Redelivered {
        request: RequestId,
        redelivery: Redelivery,
    },
    /// v2: the agent took this prompt into the conversation.
    Inserted {
        id: PromptId,
        prompt: Vec<ContentBlock>,
    },
    /// v2: the session's foreground state changed.
    State(Activity),
    #[cfg(feature = "v2")]
    Background,
    /// Answer a request to set a config option: with every option as it now
    /// stands, or why it was not set.
    Configured {
        request: RequestId,
        result: Result<Vec<SessionConfigOption>, String>,
    },
    /// Tell the client how much of the account's usage limits is used.
    UsageLimits(AccountUsage),
    /// Tell the client what the agent is at, or that it no longer is.
    Doing(Option<Doing>),
    /// Answer a request for what fills the context window.
    ContextRead {
        request: RequestId,
        result: Result<ContextBreakdown, String>,
    },
    /// Answer a request about the MCP servers.
    McpAnswered {
        request: RequestId,
        result: Result<McpAnswer, String>,
    },
}

/// A prompt queued while a turn runs, until the agent takes it in.
#[derive(Clone, Debug, PartialEq)]
pub struct Held {
    pub id: PromptId,
    pub prompt: Vec<ContentBlock>,
    /// How it reaches the agent, as the agent honours it.
    pub delivery: Delivery,
}

/// What became of a request to change a queued prompt's delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Redelivery {
    /// It is queued with the delivery asked for, as the agent honours it.
    Changed,
    /// The agent took it in before it could be changed.
    Taken,
    /// The agent was given it and cannot give it back; it stays as it was.
    Kept,
    /// No queued prompt has that id.
    Absent,
}

#[derive(Debug)]
struct Prompt {
    id: PromptId,
    prompt: Vec<ContentBlock>,
    context: Vec<String>,
    key: Option<String>,
    /// The requests answered when this prompt is.
    waiting: Vec<RequestId>,
    delivery: Delivery,
    /// When it came, among the session's prompts.
    came: u64,
    /// When it was last delivered to the agent, which queues it there.
    given: u64,
}

/// A prompt the agent is asked to give back, and what becomes of it.
#[derive(Debug)]
struct Recall {
    prompt: Prompt,
    /// The delivery it is queued with once given back; none to remove it.
    then: Option<Delivery>,
    /// The queue requests answered once the agent answers.
    waiting: Vec<QueueRequest>,
}

#[derive(Clone, Copy, Debug)]
enum QueueRequest {
    Remove(RequestId),
    Deliver(RequestId),
}

#[derive(Debug)]
struct Turn {
    prompt: Prompt,
    /// Whether the agent said it took the prompt.
    taken: bool,
    /// Prompts the agent took into this turn after its own, answered with it
    /// on ACP v1.
    joined: Vec<Prompt>,
}

#[derive(Debug)]
enum Key {
    /// Held or in flight, under this prompt id.
    Pending(PromptId),
    /// Its turn ended so.
    Done(Outcome),
}

/// One session's state. See the module documentation.
#[derive(Debug)]
pub struct Session {
    #[cfg(feature = "v2")]
    background: Option<Vec<agent_client_protocol::v2::schema::BackgroundWork>>,
    #[cfg(feature = "v2")]
    reported_background: bool,
    id: SessionId,
    view: ClientView,
    delivering: Delivering,
    /// Prompts held until the turn in flight ends, or until the agent took
    /// its prompt, for one to be delivered into it.
    held: VecDeque<Prompt>,
    /// Prompts delivered to the agent during the turn in flight, which it has
    /// not taken in yet, `now` ones first; they run before those still held.
    handed: VecDeque<Prompt>,
    /// Prompts the agent was asked to give back and has not answered for.
    recalling: Vec<Recall>,
    /// The last of the stamps that order the prompts.
    stamped: u64,
    turn: Option<Turn>,
    cancelling: bool,
    keys: HashMap<String, Key>,
    /// Ids of prompts the agent's history holds, for keys the session has
    /// not seen since it was loaded.
    remembered: HashSet<PromptId>,
    asks: HashMap<AskId, Question>,
    /// Rules the user allowed for the rest of the session.
    always: HashSet<String>,
    /// The held prompts wait for the next prompt, as the last turn needed a
    /// sign-in and sending them would fail the same way.
    paused: bool,
    /// How often each key's prompt failed for a sign-in, so that its resend
    /// goes under an id the agent has not seen.
    retries: HashMap<String, u32>,
    /// The session's title, and whether the user set it.
    title: Option<(String, bool)>,
    /// What the client was last told the agent is at.
    doing: Option<Doing>,
    /// The config options the agent offers, as they last stood.
    config_options: Vec<SessionConfigOption>,
    configuring: HashSet<ChangeId>,
    /// Whether the client offers a prompt the agent suggested.
    #[cfg(feature = "prompt-suggestions")]
    suggesting: bool,
    /// The client cancelled since the last turn began: what the agent
    /// suggests after the cancelled turn is not offered.
    #[cfg(feature = "prompt-suggestions")]
    withheld: bool,
}

impl Session {
    pub fn new(id: SessionId, view: ClientView) -> Self {
        Self {
            #[cfg(feature = "v2")]
            background: None,
            #[cfg(feature = "v2")]
            reported_background: false,
            id,
            view,
            delivering: Delivering::HOLD,
            held: VecDeque::new(),
            handed: VecDeque::new(),
            recalling: Vec::new(),
            stamped: 0,
            turn: None,
            cancelling: false,
            keys: HashMap::new(),
            remembered: HashSet::new(),
            asks: HashMap::new(),
            always: HashSet::new(),
            paused: false,
            retries: HashMap::new(),
            title: None,
            doing: None,
            config_options: Vec::new(),
            configuring: HashSet::new(),
            #[cfg(feature = "prompt-suggestions")]
            suggesting: false,
            #[cfg(feature = "prompt-suggestions")]
            withheld: false,
        }
    }

    /// The session of an agent that honours `delivering`; without it, every
    /// prompt sent during a turn is held until the turn ends.
    pub fn with_delivering(mut self, delivering: Delivering) -> Self {
        self.delivering = delivering;
        self
    }

    /// The last complete background snapshot, or a conservative unknown item
    /// if a backend that reported work has lost coverage.
    #[cfg(feature = "v2")]
    pub fn background(&self) -> Option<Vec<agent_client_protocol::v2::schema::BackgroundWork>> {
        self.background
            .clone()
            .or_else(|| self.reported_background.then(|| vec![unknown_background()]))
    }

    pub fn id(&self) -> &SessionId {
        &self.id
    }

    /// The session's title, once it has one.
    pub fn title(&self) -> Option<&str> {
        self.title.as_ref().map(|(title, _)| title.as_str())
    }

    /// The user set the session's title; it wins over the agent's from now
    /// on.
    pub fn retitle(&mut self, title: String) -> Vec<Effect> {
        let mut effects = Vec::new();
        self.titled(title, true, &mut effects);
        effects
    }

    /// Takes `title` unless the user's title stands, and tells it if it
    /// changed.
    fn titled(&mut self, title: String, by_user: bool, effects: &mut Vec<Effect>) {
        let user_set = self.title.as_ref().is_some_and(|(_, user)| *user);
        if user_set && !by_user {
            return;
        }
        if self.title() == Some(title.as_str()) {
            self.title = Some((title, by_user || user_set));
            return;
        }
        self.title = Some((title.clone(), by_user));
        effects.push(Effect::Update {
            session: self.id.clone(),
            update: SessionUpdate::SessionInfoUpdate(SessionInfoUpdate::new().title(title)),
        });
    }

    /// The config options the agent offers the session as it opens.
    pub fn offer(&mut self, options: Vec<SessionConfigOption>) {
        self.config_options = options;
    }

    /// The config options the agent offers, as they now stand.
    pub fn config_options(&self) -> Vec<SessionConfigOption> {
        self.config_options.clone()
    }

    /// The client asked to set a config option (`session/set_config_option`).
    /// An option the agent does not offer, or a value it does not list, is
    /// refused here; the agent is asked to make the rest.
    pub fn set_config_option(
        &mut self,
        request: RequestId,
        config: SessionConfigId,
        value: SessionConfigOptionValue,
    ) -> Vec<Effect> {
        let Some(option) = self
            .config_options
            .iter()
            .find(|option| option.id == config)
        else {
            return vec![Effect::Configured {
                request,
                result: Err(format!("the agent offers no config option {}", config.0)),
            }];
        };
        if !offers(option, &value) {
            return vec![Effect::Configured {
                request,
                result: Err(format!("{} takes no such value", config.0)),
            }];
        }
        self.configuring.insert(ChangeId(request.0));
        vec![Effect::Agent(AgentCommand::SetConfigOption {
            change: ChangeId(request.0),
            config,
            value,
        })]
    }

    /// The client asked what fills the context window
    /// (`_acp-adapter/session/context`). A turn in flight goes on.
    pub fn read_context(&mut self, request: RequestId) -> Vec<Effect> {
        vec![Effect::Agent(AgentCommand::ReadContext {
            read: ReadId(request.0),
        })]
    }

    /// The client asked for the MCP servers, or for a change to one
    /// (`_acp-adapter/session/mcp`). A turn in flight goes on.
    pub fn ask_mcp(&mut self, request: RequestId, ask: McpAsk) -> Vec<Effect> {
        vec![Effect::Agent(AgentCommand::Mcp {
            read: ReadId(request.0),
            ask,
        })]
    }

    /// Whether a turn is in flight.
    pub fn busy(&self) -> bool {
        self.turn.is_some()
    }

    /// The prompts queued, in the order they will run: those delivered to the
    /// agent first, as it has not taken them in yet, then those held.
    pub fn held(&self) -> Vec<Held> {
        self.handed
            .iter()
            .chain(self.recalling.iter().map(|recall| &recall.prompt))
            .chain(&self.held)
            .map(|prompt| Held {
                id: prompt.id.clone(),
                prompt: prompt.prompt.clone(),
                delivery: prompt.delivery,
            })
            .collect()
    }

    /// Records prompt ids the agent's history holds, so that a resent keyed
    /// prompt is recognised after the adapter restarted.
    pub fn remember(&mut self, ids: impl IntoIterator<Item = PromptId>) {
        self.remembered.extend(ids);
    }

    /// The id a prompt is sent under: derived from its key, so the agent's
    /// history records the key with the message, or new.
    fn prompt_id(&self, key: Option<&str>) -> PromptId {
        let id = match key {
            Some(key) => {
                let name = match self.retries.get(key) {
                    Some(retry) => format!("{}\n{key}\n{retry}", self.id.0),
                    None => format!("{}\n{key}", self.id.0),
                };
                uuid::Uuid::new_v5(&PROMPT_NAMESPACE, name.as_bytes())
            }
            None => uuid::Uuid::new_v4(),
        };
        PromptId(id.to_string())
    }

    /// The client submitted a prompt under `request`.
    pub fn prompt(&mut self, request: RequestId, submit: Submit) -> Vec<Effect> {
        let mut effects = Vec::new();
        if let Some(key) = &submit.key {
            if key.is_empty() || key.chars().count() > KEY_LIMIT {
                effects.push(Effect::Respond {
                    request,
                    outcome: Outcome::Invalid(format!(
                        "an idempotency key has 1 to {KEY_LIMIT} characters"
                    )),
                });
                return effects;
            }
            match self.keys.get(key) {
                Some(Key::Done(outcome)) => {
                    effects.push(Effect::Respond {
                        request,
                        outcome: outcome.clone(),
                    });
                    return effects;
                }
                Some(Key::Pending(id)) => {
                    let id = id.clone();
                    if let Some(prompt) = self.prompt_mut(&id) {
                        prompt.waiting.push(request);
                    }
                    return effects;
                }
                None => {}
            }
        }
        let id = self.prompt_id(submit.key.as_deref());
        if self.remembered.contains(&id) {
            // Taken before the adapter restarted; how its turn ended is not
            // known, only that it ran.
            let outcome = if self.v2() {
                Outcome::Inserted(id)
            } else {
                Outcome::Stopped(StopReason::EndTurn)
            };
            if let Some(key) = submit.key {
                self.keys.insert(key, Key::Done(outcome.clone()));
            }
            effects.push(Effect::Respond { request, outcome });
            return effects;
        }
        if let Some(key) = &submit.key {
            self.keys.insert(key.clone(), Key::Pending(id.clone()));
        }
        let prompt = Prompt {
            id,
            prompt: submit.prompt,
            context: submit.context,
            key: submit.key,
            waiting: vec![request],
            delivery: self.delivering.honoured(submit.delivery),
            came: self.stamp(),
            given: 0,
        };
        #[cfg(feature = "prompt-suggestions")]
        self.unsuggest(&mut effects);
        if self.idle() {
            self.send(prompt, &mut effects);
        } else {
            self.held.push_back(prompt);
            effects.push(Effect::QueueChanged);
            self.hand_over(&mut effects);
        }
        if self.turn.is_none() && self.paused {
            // The user is presumably signed in again: what waited goes
            // first.
            self.paused = false;
            if let Some(next) = self.held.pop_front() {
                self.send(next, &mut effects);
            }
        }
        effects
    }

    fn prompt_mut(&mut self, id: &PromptId) -> Option<&mut Prompt> {
        let turn = self
            .turn
            .iter_mut()
            .flat_map(|turn| std::iter::once(&mut turn.prompt).chain(turn.joined.iter_mut()));
        turn.chain(self.handed.iter_mut())
            .chain(self.recalling.iter_mut().map(|recall| &mut recall.prompt))
            .chain(self.held.iter_mut())
            .find(|prompt| &prompt.id == id)
    }

    /// Whether nothing runs or waits, so a prompt goes to the agent at once.
    fn idle(&self) -> bool {
        self.turn.is_none() && self.held.is_empty() && self.recalling.is_empty()
    }

    /// Takes back from the agent the prompts delivered to it that it has not
    /// taken in, and gives them in order. Their answers are not waited for.
    fn take_back(&mut self, effects: &mut Vec<Effect>) -> Vec<Prompt> {
        let handed: Vec<Prompt> = self.handed.drain(..).collect();
        if !handed.is_empty() {
            effects.push(Effect::Agent(AgentCommand::Withdraw {
                ids: handed.iter().map(|prompt| prompt.id.clone()).collect(),
            }));
        }
        handed
    }

    /// Whether a prompt can be delivered into the turn in flight: the agent
    /// took the turn's own prompt, and the turn is not being stopped.
    fn deliverable(&self) -> bool {
        !self.cancelling && self.turn.as_ref().is_some_and(|turn| turn.taken)
    }

    /// Delivers every held prompt that asks to be delivered during a turn,
    /// once the turn can take it.
    fn hand_over(&mut self, effects: &mut Vec<Effect>) {
        if !self.deliverable()
            || self
                .held
                .iter()
                .all(|prompt| prompt.delivery == Delivery::Later)
        {
            return;
        }
        let (later, handed): (VecDeque<Prompt>, VecDeque<Prompt>) = self
            .held
            .drain(..)
            .partition(|prompt| prompt.delivery == Delivery::Later);
        self.held = later;
        for prompt in handed {
            self.give(prompt, effects);
        }
    }

    /// Delivers `prompt` into the turn in flight. The agent runs a `now`
    /// prompt before a `next` one, so it is queued so.
    fn give(&mut self, mut prompt: Prompt, effects: &mut Vec<Effect>) {
        prompt.given = self.stamp();
        effects.push(Effect::Agent(AgentCommand::Deliver {
            id: prompt.id.clone(),
            prompt: prompt.prompt.clone(),
            delivery: prompt.delivery,
            context: prompt.context.clone(),
        }));
        self.place(prompt);
    }

    /// Puts `prompt`, which the agent has, among those delivered, where the
    /// agent queues it: `now` ones first, each in the order it was given.
    fn place(&mut self, prompt: Prompt) {
        let now = prompt.delivery == Delivery::Now;
        let index = self
            .handed
            .iter()
            .position(|handed| {
                let handed_now = handed.delivery == Delivery::Now;
                (now && !handed_now) || (now == handed_now && handed.given > prompt.given)
            })
            .unwrap_or(self.handed.len());
        self.handed.insert(index, prompt);
    }

    /// Holds `prompt` again among the held ones, in the order prompts came.
    fn hold(&mut self, prompt: Prompt) {
        let index = self
            .held
            .iter()
            .position(|held| held.came > prompt.came)
            .unwrap_or(self.held.len());
        self.held.insert(index, prompt);
    }

    fn stamp(&mut self) -> u64 {
        self.stamped += 1;
        self.stamped
    }

    /// Queues `prompt` again, given back by the agent: delivered into the
    /// turn in flight if it asks for that and the turn can take it, held
    /// otherwise.
    fn requeue(&mut self, prompt: Prompt, effects: &mut Vec<Effect>) {
        if prompt.delivery != Delivery::Later && self.deliverable() {
            self.give(prompt, effects);
        } else {
            self.hold(prompt);
        }
    }

    /// Removes a queued prompt (`_acp-adapter/queue/remove`), answered with
    /// [`Effect::Removed`]. A held prompt is removed at once; one delivered to
    /// the agent is asked back from it, when the agent gives prompts back,
    /// and removed once it did.
    pub fn remove(&mut self, request: RequestId, id: &PromptId) -> Vec<Effect> {
        let mut effects = Vec::new();
        if let Some(index) = self.held.iter().position(|prompt| &prompt.id == id) {
            let prompt = self.held.remove(index).expect("found");
            self.drop_prompt(prompt, &mut effects);
            effects.push(Effect::QueueChanged);
            effects.push(Effect::Removed {
                request,
                removed: true,
            });
        } else if let Some(recall) = self
            .recalling
            .iter_mut()
            .find(|recall| &recall.prompt.id == id)
        {
            recall.then = None;
            recall.waiting.push(QueueRequest::Remove(request));
        } else if self.delivering.recall
            && let Some(index) = self.handed.iter().position(|prompt| &prompt.id == id)
        {
            let prompt = self.handed.remove(index).expect("found");
            self.recall(prompt, None, QueueRequest::Remove(request), &mut effects);
        } else {
            effects.push(Effect::Removed {
                request,
                removed: false,
            });
        }
        effects
    }

    /// Changes how a queued prompt is delivered
    /// (`_acp-adapter/queue/deliver`), answered with [`Effect::Redelivered`].
    /// A held prompt changes at once, and is delivered if it now asks to be
    /// and the turn can take it; one delivered to the agent is asked back
    /// from it, when the agent gives prompts back, and queued again once it
    /// did.
    pub fn deliver(&mut self, request: RequestId, id: &PromptId, asked: Delivery) -> Vec<Effect> {
        let delivery = self.delivering.honoured(asked);
        let mut effects = Vec::new();
        let redelivery = if let Some(prompt) = self.held.iter_mut().find(|prompt| &prompt.id == id)
        {
            if prompt.delivery != delivery {
                prompt.delivery = delivery;
                self.hand_over(&mut effects);
                effects.push(Effect::QueueChanged);
            }
            Redelivery::Changed
        } else if let Some(recall) = self
            .recalling
            .iter_mut()
            .find(|recall| &recall.prompt.id == id)
        {
            recall.then = Some(delivery);
            recall.waiting.push(QueueRequest::Deliver(request));
            return effects;
        } else if let Some(index) = self.handed.iter().position(|prompt| &prompt.id == id) {
            if self.handed[index].delivery == delivery {
                Redelivery::Changed
            } else if !self.delivering.recall {
                Redelivery::Kept
            } else {
                let prompt = self.handed.remove(index).expect("found");
                self.recall(
                    prompt,
                    Some(delivery),
                    QueueRequest::Deliver(request),
                    &mut effects,
                );
                return effects;
            }
        } else if self.turn.as_ref().is_some_and(|turn| {
            turn.prompt.id == *id || turn.joined.iter().any(|prompt| prompt.id == *id)
        }) {
            Redelivery::Taken
        } else {
            Redelivery::Absent
        };
        effects.push(Effect::Redelivered {
            request,
            redelivery,
        });
        effects
    }

    /// Asks the agent to give back `prompt`, delivered to it, to become what
    /// `then` says once it did.
    fn recall(
        &mut self,
        prompt: Prompt,
        then: Option<Delivery>,
        request: QueueRequest,
        effects: &mut Vec<Effect>,
    ) {
        effects.push(Effect::Agent(AgentCommand::Withdraw {
            ids: vec![prompt.id.clone()],
        }));
        self.recalling.push(Recall {
            prompt,
            then,
            waiting: vec![request],
        });
    }

    /// Answers the queue requests waiting on a recall: the prompt was given
    /// back and became what `then` says, or, without `given_back`, the agent
    /// kept it.
    fn answer_recall(
        waiting: Vec<QueueRequest>,
        given_back: bool,
        then: Option<Delivery>,
        effects: &mut Vec<Effect>,
    ) {
        for request in waiting {
            effects.push(match request {
                QueueRequest::Remove(request) => Effect::Removed {
                    request,
                    removed: given_back && then.is_none(),
                },
                QueueRequest::Deliver(request) => Effect::Redelivered {
                    request,
                    redelivery: match (given_back, then) {
                        (false, _) => Redelivery::Taken,
                        (true, Some(_)) => Redelivery::Changed,
                        (true, None) => Redelivery::Absent,
                    },
                },
            });
        }
    }

    /// The agent answered whether it gave back `id`.
    fn recalled(&mut self, id: PromptId, recalled: bool, effects: &mut Vec<Effect>) {
        let Some(index) = self
            .recalling
            .iter()
            .position(|recall| recall.prompt.id == id)
        else {
            return;
        };
        let Recall {
            mut prompt,
            then,
            waiting,
        } = self.recalling.remove(index);
        Self::answer_recall(waiting, recalled, then, effects);
        match (recalled, then) {
            (false, _) => self.place(prompt),
            (true, None) => self.drop_prompt(prompt, effects),
            (true, Some(delivery)) => {
                prompt.delivery = delivery;
                self.requeue(prompt, effects);
            }
        }
        effects.push(Effect::QueueChanged);
        self.start_next(effects);
    }

    /// Runs what comes next once no turn runs: the first prompt the agent
    /// was delivered, which it runs by itself, or else the first held. A
    /// held one waits while the agent is still to answer whether it gives a
    /// prompt back, as it may run that one.
    fn start_next(&mut self, effects: &mut Vec<Effect>) {
        if self.turn.is_some() || self.paused {
            return;
        }
        if let Some(next) = self.handed.pop_front() {
            self.run(next, effects);
            effects.push(Effect::QueueChanged);
        } else if self.recalling.is_empty()
            && let Some(next) = self.held.pop_front()
        {
            self.send(next, effects);
            effects.push(Effect::QueueChanged);
        }
    }

    fn send(&mut self, prompt: Prompt, effects: &mut Vec<Effect>) {
        self.paused = false;
        effects.push(Effect::Agent(AgentCommand::Prompt {
            id: prompt.id.clone(),
            prompt: prompt.prompt.clone(),
            context: prompt.context.clone(),
        }));
        self.run(prompt, effects);
    }

    /// The turn of `prompt`, which the agent has been given, runs.
    fn run(&mut self, prompt: Prompt, effects: &mut Vec<Effect>) {
        #[cfg(feature = "prompt-suggestions")]
        {
            self.unsuggest(effects);
            self.withheld = false;
        }
        self.turn = Some(Turn {
            prompt,
            taken: false,
            joined: Vec::new(),
        });
        if self.v2() {
            effects.push(Effect::State(Activity::Running));
        }
    }

    fn v2(&self) -> bool {
        self.view.protocol == Protocol::V2
    }

    /// Offers `prompt` as the next prompt, unless a turn runs or a prompt
    /// waits: the agent suggests after its turn ended, so a suggestion that
    /// comes then lost the race to the user's next prompt.
    #[cfg(feature = "prompt-suggestions")]
    fn suggest(&mut self, prompt: Vec<ContentBlock>, effects: &mut Vec<Effect>) {
        if !self.view.prompt_suggestions || self.withheld || !self.idle() {
            return;
        }
        self.suggesting = true;
        effects.push(self.suggestions(vec![PromptSuggestion::new(prompt)]));
    }

    /// Withdraws the suggestion the client offers, if it offers one.
    #[cfg(feature = "prompt-suggestions")]
    fn unsuggest(&mut self, effects: &mut Vec<Effect>) {
        if std::mem::take(&mut self.suggesting) {
            effects.push(self.suggestions(Vec::new()));
        }
    }

    #[cfg(feature = "prompt-suggestions")]
    fn suggestions(&self, suggestions: Vec<PromptSuggestion>) -> Effect {
        Effect::Update {
            session: self.id.clone(),
            update: SessionUpdate::PromptSuggestionsUpdate(PromptSuggestionsUpdate::new(
                suggestions,
            )),
        }
    }

    /// v2: the client closed the session (`session/close`). What is held is
    /// dropped, the turn in flight is interrupted and ended at once, and the
    /// session tells it is idle.
    pub fn close(&mut self) -> Vec<Effect> {
        let mut effects = self.cancel();
        self.finish(Outcome::Stopped(StopReason::Cancelled), &mut effects);
        self.cancel_asks(&mut effects);
        effects
    }

    /// The agent is at `doing` now; tells the client if that is news.
    fn does(&mut self, doing: Option<Doing>, effects: &mut Vec<Effect>) {
        if self.doing != doing {
            self.doing = doing.clone();
            effects.push(Effect::Doing(doing));
        }
    }

    /// Stops the turn in flight, once, and closes its questions.
    fn interrupt(&mut self, effects: &mut Vec<Effect>) {
        if self.turn.is_none() || self.cancelling {
            return;
        }
        self.cancelling = true;
        self.does(None, effects);
        effects.push(Effect::Agent(AgentCommand::Interrupt));
        for ask in self.withdraw_asks(effects) {
            effects.push(Effect::Agent(AgentCommand::Answer {
                ask,
                answer: Answer::Cancelled,
            }));
        }
    }

    /// Withdraws every open question from the client, and gives their ids.
    fn withdraw_asks(&mut self, effects: &mut Vec<Effect>) -> Vec<AskId> {
        let mut asks: Vec<AskId> = self.asks.drain().map(|(ask, _)| ask).collect();
        asks.sort();
        effects.extend(asks.iter().map(|ask| Effect::Withdraw { ask: ask.clone() }));
        asks
    }

    /// Withdraws questions and releases native agents still waiting on them.
    fn cancel_asks(&mut self, effects: &mut Vec<Effect>) {
        for question in self.asks.values() {
            if let Question::Prompt {
                session, tool_call, ..
            } = question
            {
                let fields = crate::acp::v1::schema::ToolCallUpdateFields::new()
                    .status(crate::acp::v1::schema::ToolCallStatus::Failed)
                    .raw_output(serde_json::json!({ "cancelled": true }));
                effects.push(Effect::Update {
                    session: session.clone(),
                    update: SessionUpdate::ToolCallUpdate(
                        crate::acp::v1::schema::ToolCallUpdate::new(
                            tool_call.tool_call_id.clone(),
                            fields,
                        ),
                    ),
                });
            }
        }
        for ask in self.withdraw_asks(effects) {
            effects.push(Effect::Agent(AgentCommand::Answer {
                ask,
                answer: Answer::Cancelled,
            }));
        }
    }

    /// Answers a prompt that never ran: its key stays unused.
    fn drop_prompt(&mut self, prompt: Prompt, effects: &mut Vec<Effect>) {
        if let Some(key) = &prompt.key {
            self.keys.remove(key);
        }
        let outcome = if self.v2() {
            Outcome::Dropped
        } else {
            Outcome::Stopped(StopReason::Cancelled)
        };
        for request in prompt.waiting {
            effects.push(Effect::Respond {
                request,
                outcome: outcome.clone(),
            });
        }
    }

    /// The client cancelled (`session/cancel`): the held prompts are dropped
    /// and the turn in flight stops.
    pub fn cancel(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        let mut dropped = self.take_back(&mut effects);
        // Already asked back; whatever the agent answers, they are dropped.
        for recall in std::mem::take(&mut self.recalling) {
            Self::answer_recall(recall.waiting, true, None, &mut effects);
            dropped.push(recall.prompt);
        }
        dropped.extend(self.held.drain(..));
        if !dropped.is_empty() {
            for prompt in dropped {
                self.drop_prompt(prompt, &mut effects);
            }
            effects.push(Effect::QueueChanged);
        }
        self.paused = false;
        #[cfg(feature = "prompt-suggestions")]
        {
            self.unsuggest(&mut effects);
            self.withheld = true;
        }
        self.interrupt(&mut effects);
        #[cfg(feature = "v2")]
        if self.turn.is_none() && self.background().is_some_and(|work| unnamed(&work)) {
            effects.push(Effect::Agent(AgentCommand::Interrupt));
        }
        if self.turn.is_none() {
            self.cancel_asks(&mut effects);
        }
        effects
    }

    /// The client answered a question.
    pub fn answered(&mut self, ask: AskId, answer: Answer) -> Vec<Effect> {
        let Some(question) = self.asks.remove(&ask) else {
            return Vec::new();
        };
        if let (
            Question::Permission {
                options,
                rule: Some(rule),
                ..
            },
            Answer::Selected { option },
        ) = (&question, &answer)
            && options.iter().any(|candidate| {
                candidate.option_id.0.as_ref() == option
                    && candidate.kind == PermissionOptionKind::AllowAlways
            })
        {
            self.always.insert(rule.clone());
        }
        if let Question::Prompt {
            questions,
            tool_call,
            session,
        } = question
        {
            let accepted = matches!(&answer, Answer::Chosen { .. });
            let output = match &answer {
                Answer::Chosen { answers } => {
                    let answers: Vec<_> = questions.iter().zip(answers).map(|(question, chosen)| serde_json::json!({ "question": question.question, "chosen": chosen })).collect();
                    serde_json::json!({ "answers": answers })
                }
                _ => serde_json::json!({ "cancelled": true }),
            };
            let mut effects = vec![Effect::Update {
                session,
                update: SessionUpdate::ToolCallUpdate(crate::acp::v1::schema::ToolCallUpdate::new(
                    tool_call.tool_call_id,
                    crate::acp::v1::schema::ToolCallUpdateFields::new()
                        .raw_output(output)
                        .status(if accepted {
                            crate::acp::v1::schema::ToolCallStatus::Completed
                        } else {
                            crate::acp::v1::schema::ToolCallStatus::Failed
                        }),
                )),
            }];
            if let Answer::Chosen { answers } = answer {
                let text = questions
                    .iter()
                    .zip(answers)
                    .map(|(question, answers)| {
                        format!("{} → {}", question.question, answers.join(", "))
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if !text.is_empty() {
                    let prompt = Prompt {
                        id: self.prompt_id(None),
                        prompt: vec![ContentBlock::from(text)],
                        context: Vec::new(),
                        key: None,
                        waiting: Vec::new(),
                        delivery: Delivery::Later,
                        came: self.stamp(),
                        given: 0,
                    };
                    if self.idle() {
                        self.send(prompt, &mut effects);
                    } else {
                        self.held.push_back(prompt);
                        effects.push(Effect::QueueChanged);
                    }
                }
            }
            return effects;
        }
        let mut effects = vec![Effect::Agent(AgentCommand::Answer { ask, answer })];
        if self.v2() && !self.asks.values().any(Question::blocking) && self.turn.is_some() {
            effects.push(Effect::State(Activity::Running));
        }
        effects
    }

    /// The agent did something.
    pub fn agent(&mut self, event: AgentEvent) -> Vec<Effect> {
        let mut effects = Vec::new();
        match event {
            #[cfg(feature = "v2")]
            AgentEvent::ConfigurationReady { .. } => {}
            #[cfg(feature = "v2")]
            AgentEvent::Background { work } => {
                self.reported_background |= work.is_some();
                if self.background != work {
                    self.background = work;
                    effects.push(Effect::Background);
                }
            }
            AgentEvent::Taken { id } => {
                if let Some(index) = self
                    .recalling
                    .iter()
                    .position(|recall| recall.prompt.id == id)
                {
                    // Taken in before the agent answered: it stays the
                    // agent's, whatever it answers.
                    let recall = self.recalling.remove(index);
                    Self::answer_recall(recall.waiting, false, recall.then, &mut effects);
                    self.place(recall.prompt);
                    self.start_next(&mut effects);
                }
                self.took(id, &mut effects);
            }
            AgentEvent::Recalled { id, recalled } => self.recalled(id, recalled, &mut effects),
            AgentEvent::Update { session, update } => {
                if let Some((session, update)) = self.route(session, update) {
                    effects.push(Effect::Update { session, update });
                }
            }
            #[cfg(feature = "v2")]
            AgentEvent::V2Update { session, update } => {
                if self.v2() {
                    effects.push(Effect::V2Update { session, update });
                }
            }
            #[cfg(feature = "turn-usage")]
            AgentEvent::TurnUsage { usage } => {
                if self.v2() {
                    effects.push(Effect::TurnUsage(usage));
                }
            }
            #[cfg(feature = "prompt-suggestions")]
            AgentEvent::Suggested { prompt } => self.suggest(prompt, &mut effects),
            AgentEvent::TurnEnded { stop } => {
                let outcome = if self.cancelling {
                    Outcome::Stopped(StopReason::Cancelled)
                } else {
                    Outcome::Stopped(stop)
                };
                self.finish(outcome, &mut effects);
            }
            AgentEvent::TurnFailed { error } => {
                let outcome = if self.cancelling {
                    Outcome::Stopped(StopReason::Cancelled)
                } else {
                    Outcome::Failed(error)
                };
                self.finish(outcome, &mut effects);
            }
            AgentEvent::SignInRequired { error } => {
                if self.cancelling {
                    self.finish(Outcome::Stopped(StopReason::Cancelled), &mut effects);
                } else {
                    self.finish(Outcome::AuthRequired(error), &mut effects);
                }
            }
            AgentEvent::Asked { ask, question } => self.asked(ask, question, &mut effects),
            AgentEvent::Withdrawn { ask } => {
                if self.asks.remove(&ask).is_some() {
                    effects.push(Effect::Withdraw { ask });
                    if self.v2()
                        && !self.asks.values().any(Question::blocking)
                        && self.turn.is_some()
                    {
                        effects.push(Effect::State(Activity::Running));
                    }
                }
            }
            AgentEvent::Titled { title, by_user } => self.titled(title, by_user, &mut effects),
            AgentEvent::ConfigOptions { options, change } => {
                self.config_options = options.clone();
                match change {
                    Some(change) => {
                        self.configuring.remove(&change);
                        effects.push(Effect::Configured {
                            request: RequestId(change.0),
                            result: Ok(options),
                        });
                    }
                    None => effects.push(Effect::Update {
                        session: self.id.clone(),
                        update: SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(options)),
                    }),
                }
            }
            AgentEvent::ConfigRefused { change, error } => {
                self.configuring.remove(&change);
                effects.push(Effect::Configured {
                    request: RequestId(change.0),
                    result: Err(error),
                });
            }
            // What a cancelled turn is still at is nothing to the client.
            AgentEvent::Doing(doing) => {
                self.does(doing.filter(|_| !self.cancelling), &mut effects);
            }
            AgentEvent::UsageLimits(usage) => effects.push(Effect::UsageLimits(usage)),
            AgentEvent::ContextRead { read, result } => effects.push(Effect::ContextRead {
                request: RequestId(read.0),
                result,
            }),
            AgentEvent::McpAnswered { read, result } => effects.push(Effect::McpAnswered {
                request: RequestId(read.0),
                result,
            }),
            AgentEvent::Exited => {
                // The questions went with the process, and so did the prompts
                // delivered to it: they are held again, to be sent first.
                // Those asked back are as good as given back.
                self.withdraw_asks(&mut effects);
                for recall in std::mem::take(&mut self.recalling).into_iter().rev() {
                    let Recall {
                        mut prompt,
                        then,
                        waiting,
                    } = recall;
                    Self::answer_recall(waiting, true, then, &mut effects);
                    match then {
                        Some(delivery) => {
                            prompt.delivery = delivery;
                            self.hold(prompt);
                        }
                        None => self.drop_prompt(prompt, &mut effects),
                    }
                }
                while let Some(prompt) = self.handed.pop_back() {
                    self.held.push_front(prompt);
                }
                let outcome = if self.cancelling {
                    Outcome::Stopped(StopReason::Cancelled)
                } else {
                    Outcome::Failed("the agent exited during the turn".into())
                };
                self.finish(outcome, &mut effects);
                self.start_next(&mut effects);
            }
        }
        effects
    }

    /// The agent took `id` in: as the turn's own prompt, or into the turn.
    fn took(&mut self, id: PromptId, effects: &mut Vec<Effect>) {
        // A turn taken to be the next prompt the agent was delivered, which
        // it has not taken in, was not: the agent runs this one first.
        if self.handed.iter().any(|prompt| prompt.id == id)
            && let Some(turn) = self
                .turn
                .take_if(|turn| !turn.taken && turn.prompt.given > 0)
        {
            self.place(turn.prompt);
            let index = self.handed.iter().position(|prompt| prompt.id == id);
            let prompt = self.handed.remove(index.expect("found")).expect("found");
            self.run(prompt, effects);
            effects.push(Effect::QueueChanged);
        }
        let v2 = self.v2();
        if self.title.is_none()
            && let Some(title) = self
                .turn
                .as_ref()
                .filter(|turn| turn.prompt.id == id)
                .and_then(|turn| prompt_title(&turn.prompt.prompt))
        {
            self.titled(title, false, effects);
        }
        if let Some(turn) = self.turn.as_mut().filter(|turn| turn.prompt.id == id) {
            turn.taken = true;
            if v2 {
                for request in turn.prompt.waiting.drain(..) {
                    effects.push(Effect::Respond {
                        request,
                        outcome: Outcome::Inserted(id.clone()),
                    });
                }
                if let Some(key) = &turn.prompt.key {
                    self.keys
                        .insert(key.clone(), Key::Done(Outcome::Inserted(id.clone())));
                }
                effects.push(Effect::Inserted {
                    id,
                    prompt: turn.prompt.prompt.clone(),
                });
            }
        } else {
            self.joined(id, effects);
        }
        self.hand_over(effects);
    }

    /// The agent took `id`, delivered to it, into the turn in flight.
    fn joined(&mut self, id: PromptId, effects: &mut Vec<Effect>) {
        let Some(index) = self.handed.iter().position(|prompt| prompt.id == id) else {
            return;
        };
        let Some(mut prompt) = self.handed.remove(index) else {
            return;
        };
        let v2 = self.v2();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if v2 {
            for request in prompt.waiting.drain(..) {
                effects.push(Effect::Respond {
                    request,
                    outcome: Outcome::Inserted(id.clone()),
                });
            }
            if let Some(key) = &prompt.key {
                self.keys
                    .insert(key.clone(), Key::Done(Outcome::Inserted(id.clone())));
            }
            effects.push(Effect::Inserted {
                id,
                prompt: prompt.prompt.clone(),
            });
        }
        turn.joined.push(prompt);
        effects.push(Effect::QueueChanged);
    }

    fn asked(&mut self, ask: AskId, question: Question, effects: &mut Vec<Effect>) {
        if self.cancelling {
            effects.push(Effect::Agent(AgentCommand::Answer {
                ask,
                answer: Answer::Cancelled,
            }));
            return;
        }
        if let Question::Permission {
            options,
            rule: Some(rule),
            ..
        } = &question
            && self.always.contains(rule)
            && let Some(option) = options
                .iter()
                .find(|option| option.kind == PermissionOptionKind::AllowAlways)
        {
            effects.push(Effect::Agent(AgentCommand::Answer {
                ask,
                answer: Answer::Selected {
                    option: option.option_id.0.to_string(),
                },
            }));
            return;
        }
        if self.asks.contains_key(&ask) {
            return;
        }
        let question = if self.view.subagents {
            question
        } else {
            self.on_session(question)
        };
        if let Question::Prompt {
            session, tool_call, ..
        } = &question
        {
            let mut call = crate::acp::v1::schema::ToolCall::new(
                tool_call.tool_call_id.clone(),
                tool_call.fields.title.clone().unwrap_or_default(),
            );
            call.update(tool_call.fields.clone());
            call.status = crate::acp::v1::schema::ToolCallStatus::InProgress;
            effects.push(Effect::Update {
                session: session.clone(),
                update: SessionUpdate::ToolCall(call),
            });
        }
        let first = question.blocking() && !self.asks.values().any(Question::blocking);
        self.asks.insert(ask.clone(), question.clone());
        effects.push(Effect::Ask { ask, question });
        if first && self.v2() && self.turn.is_some() {
            effects.push(Effect::State(Activity::RequiresAction));
        }
    }

    /// The question asked on the session itself, for a client that does not
    /// take subagent sessions.
    fn on_session(&self, question: Question) -> Question {
        let id = self.id.clone();
        match question {
            Question::Form { mut request, .. } => {
                if let crate::acp::v1::schema::ElicitationMode::Form(form) = &mut request.mode
                    && let crate::acp::v1::schema::ElicitationScope::Session(scope) =
                        &mut form.scope
                {
                    scope.session_id = id.clone();
                }
                Question::Form {
                    session: id,
                    request,
                }
            }

            Question::Permission {
                tool_call,
                options,
                rule,
                ..
            } => Question::Permission {
                session: id,
                tool_call,
                options,
                rule,
            },
            Question::Prompt {
                tool_call,
                questions,
                ..
            } => Question::Prompt {
                session: id,
                tool_call,
                questions,
            },
            Question::Choice {
                tool_call,
                questions,
                ..
            } => Question::Choice {
                session: id,
                tool_call,
                questions,
            },
        }
    }

    /// Where an update goes, if anywhere, for what the client takes.
    fn route(
        &self,
        session: SessionId,
        update: SessionUpdate,
    ) -> Option<(SessionId, SessionUpdate)> {
        if !self.view.compaction
            && matches!(
                update,
                SessionUpdate::CompactionUpdate(_) | SessionUpdate::CompactionSummaryChunk(_)
            )
        {
            return None;
        }
        if self.view.subagents {
            return Some((session, update));
        }
        match update {
            SessionUpdate::SubagentUpdate(_) => None,
            _ if session == self.id => Some((session, update)),
            // A subagent's tool calls keep their own ids, which no call of
            // the session shares; its words and plans would read as the
            // agent's own.
            SessionUpdate::ToolCall(_) | SessionUpdate::ToolCallUpdate(_) => {
                Some((self.id.clone(), update))
            }
            _ => None,
        }
    }

    /// Ends the turn in flight with `outcome` and sends the next held prompt.
    fn finish(&mut self, outcome: Outcome, effects: &mut Vec<Effect>) {
        self.does(None, effects);
        let Some(turn) = self.turn.take() else {
            return;
        };
        self.cancelling = false;
        if matches!(outcome, Outcome::Stopped(StopReason::EndTurn)) {
            let retained: HashMap<_, _> = self
                .asks
                .extract_if(|_, question| !question.blocking())
                .collect();
            self.cancel_asks(effects);
            self.asks = retained;
        } else {
            self.cancel_asks(effects);
        }
        let signed_out = matches!(outcome, Outcome::AuthRequired(_));
        let ending = match &outcome {
            Outcome::Stopped(stop) => Ending::Stopped(*stop),
            Outcome::Failed(error) => Ending::Failed(error.clone()),
            Outcome::AuthRequired(error) => Ending::AuthRequired(error.clone()),
            Outcome::Invalid(error) => Ending::Failed(error.clone()),
            Outcome::Inserted(_) | Outcome::Dropped => Ending::Stopped(StopReason::EndTurn),
        };
        // A v2 request still waiting was never answered at insertion: one
        // that ran is answered as inserted now, one that was cancelled
        // before it ran as dropped.
        let outcome = match outcome {
            Outcome::Stopped(StopReason::Cancelled) if self.v2() && !turn.taken => Outcome::Dropped,
            Outcome::Stopped(_) if self.v2() => Outcome::Inserted(turn.prompt.id.clone()),
            outcome => outcome,
        };
        if self.v2() && turn.taken {
            // Its key was recorded as inserted when it was taken, and ACP v2
            // answers a resend of an insertion with its message id, whatever
            // the turn came to.
        } else if let Some(key) = &turn.prompt.key {
            if signed_out {
                // An error leaves the key unused; the agent may have recorded
                // the id, so the resend goes under a new one.
                self.keys.remove(key);
                *self.retries.entry(key.clone()).or_default() += 1;
            } else if (!turn.taken
                && matches!(
                    outcome,
                    Outcome::Failed(_) | Outcome::Stopped(StopReason::Cancelled)
                ))
                || outcome == Outcome::Dropped
            {
                // It failed or was cancelled before the agent took it, so it
                // never ran and a resend may run it.
                self.keys.remove(key);
            } else {
                self.keys.insert(key.clone(), Key::Done(outcome.clone()));
            }
        }
        for request in turn.prompt.waiting {
            effects.push(Effect::Respond {
                request,
                outcome: outcome.clone(),
            });
        }
        // Prompts taken into the turn ran, and end as it ended. On ACP v2
        // they were answered when taken.
        for prompt in turn.joined {
            if let Some(key) = &prompt.key
                && !self.v2()
            {
                if signed_out {
                    self.keys.remove(key);
                    *self.retries.entry(key.clone()).or_default() += 1;
                } else {
                    self.keys.insert(key.clone(), Key::Done(outcome.clone()));
                }
            }
            for request in prompt.waiting {
                effects.push(Effect::Respond {
                    request,
                    outcome: outcome.clone(),
                });
            }
        }
        if self.v2() {
            effects.push(Effect::State(Activity::Idle(ending)));
        }
        if signed_out {
            // Nothing runs before the sign-in, what the agent was handed
            // included.
            for prompt in self.take_back(effects).into_iter().rev() {
                self.held.push_front(prompt);
            }
            self.paused = true;
        }
        self.start_next(effects);
    }
}

/// Whether `option` takes `value`: a boolean for a boolean option, one of
/// its listed values for a select.
fn offers(option: &SessionConfigOption, value: &SessionConfigOptionValue) -> bool {
    match (&option.kind, value) {
        (SessionConfigKind::Boolean(_), SessionConfigOptionValue::Boolean { .. }) => true,
        (SessionConfigKind::Select(select), SessionConfigOptionValue::ValueId { value }) => {
            match &select.options {
                SessionConfigSelectOptions::Ungrouped(options) => {
                    options.iter().any(|option| &option.value == value)
                }
                SessionConfigSelectOptions::Grouped(groups) => groups
                    .iter()
                    .flat_map(|group| &group.options)
                    .any(|option| &option.value == value),
                _ => false,
            }
        }
        _ => false,
    }
}

/// The longest title a prompt gives a session, in characters.
const TITLE_LIMIT: usize = 60;

/// A title from a prompt: the first line of its text, trimmed and cut to
/// [`TITLE_LIMIT`].
fn prompt_title(prompt: &[ContentBlock]) -> Option<String> {
    let line = prompt.iter().find_map(|block| match block {
        ContentBlock::Text(text) => text
            .text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty()),
        _ => None,
    })?;
    if line.chars().count() <= TITLE_LIMIT {
        return Some(line.to_string());
    }
    let cut: String = line.chars().take(TITLE_LIMIT - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

#[cfg(test)]
mod tests;

mod checkpoint;
pub use checkpoint::{Checkpoint, Restoration};

/// The work a backend that reported work leaves once it can no longer
/// account for it.
#[cfg(feature = "v2")]
pub(crate) fn unknown_background() -> agent_client_protocol::v2::schema::BackgroundWork {
    unreported_work("coverage_lost")
}

/// Whether `work` holds work the agent runs that it cannot name.
#[cfg(feature = "v2")]
fn unnamed(work: &[agent_client_protocol::v2::schema::BackgroundWork]) -> bool {
    use agent_client_protocol::v2::schema::BackgroundWork;
    work.iter()
        .any(|item| matches!(item, BackgroundWork::Other(other) if other.kind == UNREPORTED_WORK))
}

/// Whether `work` says the agent runs a turn nobody prompted. Work the adapter
/// only lost track of does not say so, and may stay listed for as long as the
/// session lives.
#[cfg(feature = "v2")]
fn runs_unasked(work: &[agent_client_protocol::v2::schema::BackgroundWork]) -> bool {
    use agent_client_protocol::v2::schema::BackgroundWork;
    work.iter().any(|item| {
        matches!(item, BackgroundWork::Other(other)
        if other.kind == UNREPORTED_WORK
            && !matches!(
                other.fields.get("reason").and_then(|reason| reason.as_str()),
                Some("uncertain" | "coverage_lost")
            ))
    })
}

#[cfg(feature = "v2")]
const UNREPORTED_WORK: &str = "_acp-adapter/unreported-work";

/// Work that was observed but cannot be accounted for, and why.
#[cfg(feature = "v2")]
pub(crate) fn unreported_work(reason: &str) -> agent_client_protocol::v2::schema::BackgroundWork {
    use agent_client_protocol::v2::schema::{BackgroundWork, OtherBackgroundWork};
    BackgroundWork::Other(OtherBackgroundWork::new(
        UNREPORTED_WORK,
        [("reason".to_string(), serde_json::json!(reason))]
            .into_iter()
            .collect(),
    ))
}
