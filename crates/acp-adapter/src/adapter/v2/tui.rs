//! Native continuations are checked outside the receive loop, then checked
//! again against the live session before returning a private command.
use super::*;
use crate::adapter::session::Checkpoint;

pub(super) struct Checked {
    id: v1::SessionId,
    generation: u64,
    scope: String,
    before: Checkpoint,
    result: crate::acp::Result<v1::CreateTerminalRequest>,
    responder: Responder<TuiResponse>,
}

fn invalid(message: impl Into<String>) -> crate::acp::Error {
    crate::acp::Error::invalid_params().data(message.into())
}

fn ready(live: &Live) -> crate::acp::Result<Checkpoint> {
    if !live.configuration_ready
        || (live.restoring.is_some() || live.applying_initial())
        || live.retitling != 0
        || live.ended
    {
        return Err(invalid("the session is not ready for its native interface"));
    }
    live.session.checkpoint().map_err(invalid)
}

impl<B: Backend> State<B> {
    pub(super) fn begin_tui(
        &mut self,
        request: TuiRequest,
        responder: Responder<TuiResponse>,
    ) -> crate::acp::Result<()> {
        let prepared = (|| {
            if !self.backend.supports_tui() {
                return Err(crate::acp::Error::method_not_found());
            }
            let scope = self
                .backend
                .checkpoint_scope()
                .ok_or_else(crate::acp::Error::method_not_found)?;
            let live = self
                .sessions
                .get(&request.session_id)
                .ok_or_else(|| not_found(&request.session_id))?;
            if live.checking.is_some() {
                return Err(invalid("a native history check is already in progress"));
            }
            Ok((scope, live.generation, live.cwd.clone(), ready(live)?))
        })();
        let (scope, generation, cwd, before) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return responder.respond_with_error(error),
        };
        let backend = self.backend.clone();
        let inbox = self.inbox.clone();
        let live = self
            .sessions
            .get_mut(&request.session_id)
            .expect("just found");
        let options = live.session.config_options();
        let profile = live.permissions.clone();
        live.checking = Some(checkpoint::Checking(tokio::spawn(async move {
            let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                backend
                    .checkpoint_ready(request.session_id.clone(), cwd.clone())
                    .await?;
                let id = request.session_id.clone();
                tokio::task::spawn_blocking(move || {
                    backend.tui_command_with_permissions(&id, &cwd, &options, profile.as_ref())
                })
                .await
                .map_err(|_| invalid("the native continuation could not be described"))?
            })
            .await
            .unwrap_or_else(|_| Err(invalid("native continuation history check timed out")));
            let _ = inbox.send(Inbox::TuiChecked(Box::new(Checked {
                id: request.session_id,
                generation,
                scope,
                before,
                result,
                responder,
            })));
        })));
        Ok(())
    }

    pub(super) fn tui_checked(&mut self, checked: Checked) -> crate::acp::Result<()> {
        let Checked {
            id,
            generation,
            scope,
            before,
            result,
            responder,
        } = checked;
        let Some(live) = self
            .sessions
            .get_mut(&id)
            .filter(|live| live.generation == generation)
        else {
            return responder.respond_with_error(crate::acp::Error::request_cancelled());
        };
        live.checking.take();
        let command = (|| {
            let terminal = result?;
            if !self.backend.supports_tui()
                || self.backend.checkpoint_scope().as_ref() != Some(&scope)
            {
                return Err(invalid(
                    "the native continuation account changed during the history check",
                ));
            }
            if ready(live)? != before {
                return Err(invalid(
                    "the session changed during the native history check",
                ));
            }
            Ok(terminal)
        })();
        match command {
            Ok(terminal) => responder.respond(TuiResponse { terminal }),
            Err(error) => responder.respond_with_error(error),
        }
    }
}
