//! The adapter's session-local state, retained by an embedding host.

use std::collections::{BTreeMap, BTreeSet};

use super::*;
use serde::{Deserialize, Serialize};

const PREFIX: &str = "1:";
const MAX_BYTES: usize = 32 << 20;

/// An opaque checkpoint. It carries session permission grants: store it privately.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Checkpoint(String);

impl std::fmt::Debug for Checkpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Checkpoint(<opaque>)")
    }
}

#[derive(Serialize, Deserialize)]
struct Saved {
    session: SessionId,
    protocol: Protocol,
    always: BTreeSet<String>,
    keys: BTreeMap<String, Outcome>,
    remembered: BTreeSet<PromptId>,
    retries: BTreeMap<String, u32>,
    title: Option<(String, bool)>,
    options: Vec<SessionConfigOption>,
    paused: bool,
}

fn selected(option: &SessionConfigOption) -> Result<SessionConfigOptionValue, String> {
    match &option.kind {
        SessionConfigKind::Select(select) => Ok(select.current_value.clone().into()),
        SessionConfigKind::Boolean(boolean) => Ok(SessionConfigOptionValue::Boolean {
            value: boolean.current_value,
        }),
        _ => Err(format!(
            "config option {} cannot be checkpointed",
            option.id.0
        )),
    }
}

impl Session {
    /// Whether no prompt, question or configuration change is in flight, nor
    /// a turn the agent runs on its own. Other background work does not count:
    /// the agent takes a prompt beside it.
    /// This does not read native history or encode private checkpoint state.
    pub fn is_idle(&self) -> bool {
        #[cfg(feature = "v2")]
        if self
            .background()
            .is_some_and(|work| super::runs_unasked(&work))
        {
            return false;
        }
        !self.in_flight()
            && self
                .keys
                .values()
                .all(|value| matches!(value, Key::Done(_)))
    }

    fn checkpoint_idle(&self) -> Result<(), String> {
        #[cfg(feature = "v2")]
        if self.background().is_some_and(|work| !work.is_empty()) {
            return Err("the agent has background work or cannot account for it".into());
        }
        if self.in_flight() {
            return Err("the session has work in flight".into());
        }
        Ok(())
    }

    fn in_flight(&self) -> bool {
        self.turn.is_some()
            || !self.held.is_empty()
            || !self.handed.is_empty()
            || !self.recalling.is_empty()
            || !self.asks.is_empty()
            || self.cancelling
            || !self.configuring.is_empty()
    }

    /// Captures adapter-owned state when no turn, held prompt or question remains.
    /// This says nothing about work the backend keeps outside the foreground turn.
    pub fn checkpoint(&self) -> Result<Checkpoint, String> {
        self.checkpoint_idle()?;
        let mut keys = BTreeMap::new();
        for (key, value) in &self.keys {
            let Key::Done(outcome) = value else {
                return Err("a prompt is still pending".into());
            };
            keys.insert(key.clone(), outcome.clone());
        }
        for option in &self.config_options {
            selected(option)?;
        }
        let saved = Saved {
            session: self.id.clone(),
            protocol: self.view.protocol,
            always: self.always.iter().cloned().collect(),
            keys,
            remembered: self.remembered.iter().cloned().collect(),
            retries: self
                .retries
                .iter()
                .map(|(key, value)| (key.clone(), *value))
                .collect(),
            title: self.title.clone(),
            options: self.config_options.clone(),
            paused: self.paused,
        };
        let encoded = serde_json::to_string(&saved).map_err(|error| error.to_string())?;
        if encoded.len() > MAX_BYTES {
            return Err("the session checkpoint is too large".into());
        }
        Ok(Checkpoint(format!("{PREFIX}{encoded}")))
    }

    fn checked_checkpoint(&self, checkpoint: &Checkpoint) -> Result<Saved, String> {
        self.checkpoint_idle()?;
        if checkpoint.0.len() > MAX_BYTES + PREFIX.len() {
            return Err("the session checkpoint is too large".into());
        }
        let encoded = checkpoint
            .0
            .strip_prefix(PREFIX)
            .ok_or("unsupported session checkpoint")?;
        let saved: Saved =
            serde_json::from_str(encoded).map_err(|_| "the session checkpoint does not read")?;
        if saved.session != self.id {
            return Err("the checkpoint belongs to another session".into());
        }
        if saved.protocol != self.view.protocol {
            return Err("the checkpoint uses another ACP version".into());
        }
        Ok(saved)
    }

    /// Prepares restoration without installing grants or changing agent options.
    pub fn restoration(&self, checkpoint: &Checkpoint) -> Result<Restoration, String> {
        Ok(Restoration {
            saved: self.checked_checkpoint(checkpoint)?,
            seen: HashSet::new(),
            last: None,
        })
    }

    /// Restores the saved adapter state once the backend's choices already match.
    pub fn restore(&mut self, checkpoint: &Checkpoint) -> Result<(), String> {
        self.restoration(checkpoint)?.finish(self)
    }
}

/// A staged restoration. Apply each returned choice to the backend, then finish
/// only after it reports the saved configuration. Do not deliver prompts meanwhile.
pub struct Restoration {
    saved: Saved,
    seen: HashSet<String>,
    last: Option<(SessionConfigId, SessionConfigOptionValue)>,
}

impl Restoration {
    /// Leaves out what the user allowed always, for a conversation that goes on
    /// in another folder: it was allowed for the old one.
    pub fn without_grants(mut self) -> Self {
        self.saved.always.clear();
        self
    }

    /// The next supported choice. Dependent choices wait until another change
    /// makes them available. An unchanged or cyclic backend is refused.
    pub fn next(
        &mut self,
        session: &Session,
    ) -> Result<Option<(SessionConfigId, SessionConfigOptionValue)>, String> {
        session.checkpoint_idle()?;
        if self.saved.session != session.id || self.saved.protocol != session.view.protocol {
            return Err("the restoration belongs to another session or ACP version".into());
        }
        if let Some((id, value)) = &self.last {
            let applied = session
                .config_options
                .iter()
                .find(|option| option.id == *id);
            if applied.map(selected).transpose()?.as_ref() != Some(value) {
                return Err("the agent did not apply the restored configuration choice".into());
            }
        }
        let mut next = None;
        let mut blocked = None;
        for wanted in &self.saved.options {
            let value = selected(wanted)?;
            let offered = session
                .config_options
                .iter()
                .find(|option| option.id == wanted.id);
            match offered {
                Some(offered) if selected(offered)? == value => {}
                Some(offered) if offers(offered, &value) => {
                    if next.is_none() {
                        next = Some((wanted.id.clone(), value));
                    }
                }
                _ => blocked = Some(wanted.id.clone()),
            }
        }
        if next.is_some() {
            let values: BTreeMap<_, _> = self
                .saved
                .options
                .iter()
                .map(|wanted| {
                    let value = session
                        .config_options
                        .iter()
                        .find(|option| option.id == wanted.id)
                        .map(selected)
                        .transpose();
                    value.map(|value| (wanted.id.0.to_string(), value))
                })
                .collect::<Result<_, _>>()?;
            let configuration =
                serde_json::to_string(&values).map_err(|error| error.to_string())?;
            if !self.seen.insert(configuration) {
                return Err("the agent made no progress restoring its configuration".into());
            }
            self.last = next.clone();
            return Ok(next);
        }
        if let Some(id) = blocked {
            return Err(format!(
                "the agent no longer offers the saved value of {}",
                id.0
            ));
        }
        Ok(None)
    }

    /// Installs grants, accepted keys and other adapter-owned state only after
    /// every saved agent choice has been applied successfully.
    pub fn finish(mut self, session: &mut Session) -> Result<(), String> {
        if self.next(session)?.is_some() {
            return Err("the agent configuration must be restored first".into());
        }
        session.always = self.saved.always.into_iter().collect();
        session.keys = self
            .saved
            .keys
            .into_iter()
            .map(|(key, outcome)| (key, Key::Done(outcome)))
            .collect();
        session.remembered = self.saved.remembered.into_iter().collect();
        session.retries = self.saved.retries.into_iter().collect();
        session.title = self.saved.title;
        session.paused = self.saved.paused;
        Ok(())
    }
}
