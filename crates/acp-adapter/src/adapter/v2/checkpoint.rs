//! Checkpoint RPCs keep configuration restoration inside the adapter's receive loop.

use super::*;
use crate::adapter::ext::{
    CheckpointRequest, CheckpointResponse, RestoreRequest, RestoreResponse, SessionCheckpoint,
};
use crate::adapter::session::{Checkpoint, Restoration};
use serde::{Deserialize, Serialize};

const MAX_TOKEN_BYTES: usize = 8 << 20;

#[derive(Serialize, Deserialize)]
struct Saved {
    version: u32,
    scope: String,
    cwd: PathBuf,
    session: Checkpoint,
}

pub(super) struct Checking(pub(super) tokio::task::JoinHandle<()>);

impl Drop for Checking {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) struct Restoring {
    plan: Restoration,
    responder: Responder<RestoreResponse>,
    change: Option<RequestId>,
    waiting: u64,
    startup: Option<Checking>,
}

impl Restoring {
    pub(super) fn fail(self, error: &str) -> crate::acp::Result<()> {
        self.responder
            .respond_with_error(crate::acp::Error::internal_error().data(error))
    }

    pub(super) fn cancel(self) -> crate::acp::Result<()> {
        self.responder
            .respond_with_error(crate::acp::Error::request_cancelled())
    }
}

fn invalid(error: impl Into<String>) -> crate::acp::Error {
    crate::acp::Error::invalid_params().data(error.into())
}

impl<B: Backend> State<B> {
    pub(super) fn begin_checkpoint(
        &mut self,
        request: CheckpointRequest,
        responder: Responder<CheckpointResponse>,
    ) -> crate::acp::Result<()> {
        let Some(scope) = self.backend.checkpoint_scope() else {
            return responder.respond_with_error(crate::acp::Error::method_not_found());
        };
        let Some(live) = self.sessions.get_mut(&request.session_id) else {
            return responder.respond_with_error(not_found(&request.session_id));
        };
        if !live.configuration_ready
            || live.checking.is_some()
            || (live.restoring.is_some() || live.applying_initial())
            || live.retitling != 0
            || live.ended
        {
            return responder.respond_with_error(invalid("the session is not ready to checkpoint"));
        }
        if let Err(error) = live.session.checkpoint() {
            return responder.respond_with_error(invalid(error));
        }
        let generation = live.generation;
        let backend = self.backend.clone();
        let cwd = live.cwd.clone();
        let inbox = self.inbox.clone();
        live.checking = Some(Checking(tokio::spawn(async move {
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                backend.checkpoint_ready(request.session_id.clone(), cwd),
            )
            .await
            .unwrap_or_else(|_| Err(invalid("native checkpoint history check timed out")));
            let _ = inbox.send(Inbox::CheckpointChecked(
                request.session_id,
                generation,
                scope,
                result,
                responder,
            ));
        })));
        Ok(())
    }

    pub(super) fn checkpoint_checked(
        &mut self,
        id: v1::SessionId,
        generation: u64,
        scope: String,
        result: crate::acp::Result<()>,
        responder: Responder<CheckpointResponse>,
    ) -> crate::acp::Result<()> {
        let Some(live) = self
            .sessions
            .get_mut(&id)
            .filter(|live| live.generation == generation)
        else {
            return responder.respond_with_error(crate::acp::Error::request_cancelled());
        };
        live.checking.take();
        if self.backend.checkpoint_scope().as_deref() != Some(&scope) {
            return responder.respond_with_error(invalid(
                "the checkpoint account changed during the history check",
            ));
        }
        match result {
            Ok(()) => self.checkpoint(CheckpointRequest { session_id: id }, responder),
            Err(error) => responder.respond_with_error(error),
        }
    }

    pub(super) fn checkpoint(
        &self,
        request: CheckpointRequest,
        responder: Responder<CheckpointResponse>,
    ) -> crate::acp::Result<()> {
        let saved = (|| {
            let scope = self
                .backend
                .checkpoint_scope()
                .ok_or_else(crate::acp::Error::method_not_found)?;
            let live = self
                .sessions
                .get(&request.session_id)
                .ok_or_else(|| not_found(&request.session_id))?;
            if !live.configuration_ready
                || (live.restoring.is_some() || live.applying_initial())
                || live.retitling != 0
                || live.ended
            {
                return Err(invalid("the session is not ready to checkpoint"));
            }
            let saved = Saved {
                version: 1,
                scope,
                cwd: live.cwd.clone(),
                session: live.session.checkpoint().map_err(invalid)?,
            };
            let encoded =
                serde_json::to_string(&saved).map_err(|_| crate::acp::Error::internal_error())?;
            if encoded.len() > MAX_TOKEN_BYTES {
                return Err(invalid("the session checkpoint is too large"));
            }
            Ok(SessionCheckpoint(encoded))
        })();
        match saved {
            Ok(checkpoint) => responder.respond(CheckpointResponse { checkpoint }),
            Err(error) => responder.respond_with_error(error),
        }
    }

    pub(super) fn restore(
        &mut self,
        request: RestoreRequest,
        responder: Responder<RestoreResponse>,
    ) -> crate::acp::Result<()> {
        let plan = (|| {
            let scope = self
                .backend
                .checkpoint_scope()
                .ok_or_else(crate::acp::Error::method_not_found)?;
            let live = self
                .sessions
                .get(&request.session_id)
                .ok_or_else(|| not_found(&request.session_id))?;
            if (live.restoring.is_some() || live.applying_initial())
                || live.prompted
                || live.retitling != 0
                || live.ended
            {
                return Err(invalid(
                    "restore before delivering any prompt or other work",
                ));
            }
            if request.checkpoint.0.len() > MAX_TOKEN_BYTES {
                return Err(invalid("the session checkpoint is too large"));
            }
            let saved: Saved = serde_json::from_str(&request.checkpoint.0)
                .map_err(|_| invalid("the session checkpoint does not read"))?;
            let taken_in = request.cwd.as_ref().unwrap_or(&live.cwd);
            if saved.version != 1 || saved.scope != scope || saved.cwd != *taken_in {
                return Err(invalid(
                    "the checkpoint belongs to another backend, account directory or folder",
                ));
            }
            let plan = live.session.restoration(&saved.session).map_err(invalid)?;
            if saved.cwd == live.cwd {
                return Ok(plan);
            }
            if !self.checkpoint_moves {
                return Err(invalid(
                    "the agent cannot move a conversation to another folder",
                ));
            }
            Ok(plan.without_grants())
        })();
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => return responder.respond_with_error(error),
        };
        let id = request.session_id;
        let waiting = self.next_request;
        self.next_request += 1;
        let live = self.sessions.get(&id).expect("just found");
        let startup = if live.configuration_ready {
            None
        } else {
            let inbox = self.inbox.clone();
            let forwarded = id.clone();
            let generation = live.generation;
            Some(Checking(tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                let _ = inbox.send(Inbox::ConfigurationExpired(forwarded, generation, waiting));
            })))
        };
        self.sessions.get_mut(&id).expect("just found").restoring = Some(Restoring {
            plan,
            responder,
            change: None,
            waiting,
            startup,
        });
        self.restore_next(&id)
    }

    pub(super) fn restore_next(&mut self, id: &v1::SessionId) -> crate::acp::Result<()> {
        let Some(live) = self.sessions.get_mut(id) else {
            return Ok(());
        };
        if !live.configuration_ready {
            return Ok(());
        }
        let Some(mut restoring) = live.restoring.take() else {
            return Ok(());
        };
        restoring.startup.take();
        match restoring.plan.next(&live.session) {
            Ok(Some((config, value))) => {
                let request = RequestId(self.next_request);
                self.next_request += 1;
                restoring.change = Some(request);
                live.restoring = Some(restoring);
                self.with_session(id, |session| {
                    session.set_config_option(request, config, value)
                });
                Ok(())
            }
            Ok(None) => match restoring.plan.finish(&mut live.session) {
                Ok(()) => restoring.responder.respond(RestoreResponse {
                    config_options: convert::config_options(&live.session.config_options()),
                }),
                Err(error) => {
                    self.with_session(id, Session::close);
                    self.forget(id);
                    restoring.responder.respond_with_error(invalid(error))
                }
            },
            Err(error) => {
                self.with_session(id, Session::close);
                self.forget(id);
                restoring.responder.respond_with_error(invalid(error))
            }
        }
    }

    pub(super) fn configuration_ready(
        &mut self,
        id: &v1::SessionId,
        ready: bool,
    ) -> crate::acp::Result<()> {
        let Some(live) = self.sessions.get_mut(id) else {
            return Ok(());
        };
        live.configuration_ready = ready;
        if ready
            && live
                .restoring
                .as_ref()
                .is_some_and(|restore| restore.change.is_none())
        {
            self.restore_next(id)
        } else {
            Ok(())
        }
    }

    pub(super) fn configuration_expired(
        &mut self,
        id: v1::SessionId,
        generation: u64,
        waiting: u64,
    ) -> crate::acp::Result<()> {
        let Some(live) = self.sessions.get_mut(&id).filter(|live| {
            live.generation == generation
                && !live.configuration_ready
                && live
                    .restoring
                    .as_ref()
                    .is_some_and(|restore| restore.waiting == waiting)
        }) else {
            return Ok(());
        };
        let restoring = live.restoring.take().expect("just found");
        self.with_session(&id, Session::close);
        self.forget(&id);
        restoring.fail("the agent did not report its startup configuration in time")
    }

    pub(super) fn restored_choice(
        &mut self,
        id: &v1::SessionId,
        request: RequestId,
        result: &Result<Vec<v1::SessionConfigOption>, String>,
    ) -> Option<crate::acp::Result<()>> {
        let live = self.sessions.get_mut(id)?;
        let restoring = live.restoring.as_ref()?;
        if restoring.change != Some(request) {
            return None;
        }
        Some(match result {
            Ok(_) => self.restore_next(id),
            Err(error) => {
                let restoring = live.restoring.take().expect("just found");
                self.with_session(id, Session::close);
                self.forget(id);
                restoring
                    .responder
                    .respond_with_error(invalid(error.clone()))
            }
        })
    }
}
