//! Waiting for the agents of a connection to end: a program that serves one
//! connection exits after it, and an agent that has not ended by then is
//! killed before it could end what it runs.

use std::convert::Infallible;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::adapter::agent::AgentEvent;

/// How long an agent's end is waited for. An agent bounds its own end; this
/// is for one that fails to, and is longer than any of theirs.
const END_TIMEOUT: Duration = Duration::from_secs(6);

/// The agents of one connection that have not ended.
pub(crate) struct Agents {
    running: Running,
    ended: mpsc::Receiver<Infallible>,
}

/// Held for as long as an agent has not ended.
#[derive(Clone)]
pub(crate) struct Running {
    _held: mpsc::Sender<Infallible>,
}

impl Agents {
    pub(crate) fn new() -> Self {
        let (held, ended) = mpsc::channel(1);
        Self {
            running: Running { _held: held },
            ended,
        }
    }

    pub(crate) fn running(&self) -> Running {
        self.running.clone()
    }

    /// Waits until every agent has ended, or for as long as one may take.
    pub(crate) async fn ended(self) {
        let Self { running, mut ended } = self;
        drop(running);
        if tokio::time::timeout(END_TIMEOUT, ended.recv())
            .await
            .is_err()
        {
            tracing::warn!("an agent did not end with its connection");
        }
    }
}

/// An agent whose events are being told, until it ends.
#[cfg(feature = "v2")]
pub(crate) struct AgentEnd(pub(crate) JoinHandle<()>);

#[cfg(feature = "v2")]
impl AgentEnd {
    /// Waits until the agent has ended, or for as long as it may take.
    pub(crate) async fn ended(self) {
        if tokio::time::timeout(END_TIMEOUT, self.0).await.is_err() {
            tracing::warn!("an agent did not end with its session");
        }
    }
}

/// Tells each of an agent's `events` until `tell` says no one listens. The
/// events are read on until the agent ends, which closing them says; the task
/// ends then.
pub(crate) fn forward(
    mut events: mpsc::UnboundedReceiver<AgentEvent>,
    running: Running,
    mut tell: impl FnMut(AgentEvent) -> bool + Send + 'static,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let _running = running;
        let mut heard = true;
        while let Some(event) = events.recv().await {
            heard = heard && tell(event);
        }
    })
}
