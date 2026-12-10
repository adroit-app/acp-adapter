//! Options are read independently of the sessions the connection keeps.

use super::*;

const MAX_QUERIES: usize = 32;
const QUERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

impl<B> Drop for State<B> {
    fn drop(&mut self) {
        for task in self.option_queries.values() {
            task.abort();
        }
    }
}

impl<B: Backend> State<B> {
    pub(super) fn read_options(
        &mut self,
        request: v2::SessionOptionsRequest,
        responder: Responder<v2::SessionOptionsResponse>,
    ) -> crate::acp::Result<()> {
        if !self.backend.supports_options() {
            return responder.respond_with_error(crate::acp::Error::method_not_found());
        }
        let permissions = match self.launch_permissions(request.meta.as_ref(), &request.cwd.0) {
            Ok(permissions) => permissions,
            Err(error) => return responder.respond_with_error(error),
        };
        if let Some(id) = &request.session_id
            && let Some(live) = self.sessions.get(&session_id(id))
            && live.cwd == request.cwd.0
            && request.additional_directories.is_empty()
        {
            if permissions
                .as_ref()
                .is_some_and(|profile| live.permissions.as_ref() != Some(profile))
            {
                return responder.respond_with_error(
                    crate::acp::Error::invalid_params()
                        .data("the live session has a different launch permission profile"),
                );
            }
            if live.applying_initial() || live.restoring.is_some() {
                return responder.respond_with_error(
                    crate::acp::Error::invalid_params()
                        .data("the session is applying startup configuration"),
                );
            }
            return responder.respond(
                v2::SessionOptionsResponse::new()
                    .config_options(convert::config_options(&live.session.config_options())),
            );
        }
        if self.option_queries.len() >= MAX_QUERIES {
            return responder.respond_with_error(
                crate::acp::Error::internal_error().data("too many option queries"),
            );
        }
        let request = serde_json::to_value(request)
            .ok()
            .and_then(convert::from_json::<v1::SessionOptionsRequest>);
        let Some(request) = request else {
            return responder.respond_with_error(crate::acp::Error::invalid_params());
        };
        let key = self.next_request;
        self.next_request += 1;
        let backend = self.backend.clone();
        let inbox = self.inbox.clone();
        let cancellation = responder.cancellation();
        let task = tokio::spawn(async move {
            let result = cancellation
                .run_until_cancelled(async {
                    tokio::time::timeout(
                        QUERY_TIMEOUT,
                        backend.session_options_with_permissions(request, permissions),
                    )
                    .await
                    .unwrap_or_else(|_| {
                        Err(crate::acp::Error::internal_error()
                            .data("the agent did not report its options in time"))
                    })
                })
                .await;
            let _ = inbox.send(Inbox::OptionsRead(key, result, responder));
        });
        self.option_queries.insert(key, task.abort_handle());
        Ok(())
    }
}

pub(super) struct Setup {
    then: Then,
    values: std::collections::VecDeque<v2::InitialSessionConfigOption>,
    changing: Option<RequestId>,
    key: u64,
    newly_opened: bool,
    _deadline: checkpoint::Checking,
}

impl<B: Backend> State<B> {
    pub(super) fn validate_initial(
        &self,
        values: &[v2::InitialSessionConfigOption],
    ) -> Result<(), crate::acp::Error> {
        if !values.is_empty() && !self.backend.supports_options() {
            return Err(crate::acp::Error::invalid_params()
                .data("the agent does not accept initial options"));
        }
        let mut seen = std::collections::HashSet::new();
        for value in values {
            if !seen.insert(&value.config_id) {
                return Err(
                    crate::acp::Error::invalid_params().data("initial options repeat a configId")
                );
            }
            let encoded = serde_json::to_value(&value.value)
                .map_err(|_| crate::acp::Error::invalid_params())?;
            if !matches!(encoded["type"].as_str(), Some("id" | "boolean")) {
                return Err(crate::acp::Error::invalid_params()
                    .data("an unsupported initial option value type"));
            }
        }
        Ok(())
    }

    pub(super) fn begin_initial(
        &mut self,
        id: &v1::SessionId,
        then: Then,
        values: Vec<v2::InitialSessionConfigOption>,
        newly_opened: bool,
    ) -> crate::acp::Result<()> {
        if !self.backend.supports_options() {
            return then.fail(
                crate::acp::Error::invalid_params()
                    .data("the agent does not accept initial options"),
            );
        }
        let Some(live) = self.sessions.get_mut(id) else {
            return then.fail(not_found(id));
        };
        let generation = live.generation;
        let key = self.next_request;
        self.next_request += 1;
        let inbox = self.inbox.clone();
        let forwarded = id.clone();
        let deadline = checkpoint::Checking(tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            let _ = inbox.send(Inbox::InitialExpired(forwarded, generation, key));
        }));
        live.initial = Some(Setup {
            then,
            values: values.into(),
            changing: None,
            key,
            newly_opened,
            _deadline: deadline,
        });
        self.initial_next(id)
    }

    pub(super) fn initial_next(&mut self, id: &v1::SessionId) -> crate::acp::Result<()> {
        let Some(live) = self.sessions.get_mut(id) else {
            return Ok(());
        };
        if !live.configuration_ready {
            return Ok(());
        }
        let Some(mut setup) = live.initial.take() else {
            return Ok(());
        };
        if setup.changing.is_some() {
            live.initial = Some(setup);
            return Ok(());
        }
        let Some(value) = setup.values.pop_front() else {
            return self.finish_setup(id, setup.then);
        };
        let config = v1::SessionConfigId::new(value.config_id.0.to_string());
        let encoded = serde_json::to_value(value.value)
            .ok()
            .and_then(convert::from_json::<v1::SessionConfigOptionValue>);
        let Some(value) = encoded else {
            live.initial = Some(setup);
            return self.fail_initial(
                id,
                crate::acp::Error::invalid_params().data("a value acp-adapter does not take"),
            );
        };
        let request = RequestId(self.next_request);
        self.next_request += 1;
        setup.changing = Some(request);
        live.initial = Some(setup);
        self.with_session(id, |session| {
            session.set_config_option(request, config, value)
        });
        Ok(())
    }

    pub(super) fn initial_choice(
        &mut self,
        id: &v1::SessionId,
        request: RequestId,
        result: &Result<Vec<v1::SessionConfigOption>, String>,
    ) -> Option<crate::acp::Result<()>> {
        let setup = self.sessions.get(id)?.initial.as_ref()?;
        if setup.changing != Some(request) {
            return None;
        }
        let _ = result;
        let key = setup.key;
        let generation = self.sessions.get(id)?.generation;
        Some({
            self.sessions
                .get_mut(id)
                .expect("just found")
                .initial
                .as_mut()
                .expect("just found")
                .changing = None;
            let _ = self
                .inbox
                .send(Inbox::InitialNext(id.clone(), generation, key));
            Ok(())
        })
    }

    pub(super) fn fail_initial(
        &mut self,
        id: &v1::SessionId,
        error: crate::acp::Error,
    ) -> crate::acp::Result<()> {
        let Some(setup) = self
            .sessions
            .get_mut(id)
            .and_then(|live| live.initial.take())
        else {
            return Ok(());
        };
        if setup.newly_opened {
            self.with_session(id, Session::close);
            self.sessions.remove(id);
        }
        setup.then.fail(error)
    }

    pub(super) fn initial_continue(
        &mut self,
        id: &v1::SessionId,
        generation: u64,
        key: u64,
    ) -> crate::acp::Result<()> {
        if self.initial_matches(id, generation, key) {
            self.initial_next(id)
        } else {
            Ok(())
        }
    }

    fn initial_matches(&self, id: &v1::SessionId, generation: u64, key: u64) -> bool {
        self.sessions.get(id).is_some_and(|live| {
            live.generation == generation
                && live.initial.as_ref().is_some_and(|setup| setup.key == key)
        })
    }

    pub(super) fn initial_expired(
        &mut self,
        id: &v1::SessionId,
        generation: u64,
        key: u64,
    ) -> crate::acp::Result<()> {
        if self.initial_matches(id, generation, key) {
            self.fail_initial(
                id,
                crate::acp::Error::internal_error()
                    .data("the agent did not apply its initial options in time"),
            )
        } else {
            Ok(())
        }
    }
}
