//! Launch metadata is validated before backend identities or processes are allocated.
use super::*;

impl<B: Backend> State<B> {
    pub(super) fn launch_permissions(
        &self,
        meta: Option<&v2::Meta>,
        cwd: &std::path::Path,
    ) -> Result<Option<crate::adapter::permissions::Profile>, crate::acp::Error> {
        let profile = crate::adapter::permissions::read(meta)?;
        if let Some(profile) = &profile {
            if !self.backend.supports_permissions() {
                return Err(crate::acp::Error::invalid_params()
                    .data("this agent does not support launch permission profiles"));
            }
            self.backend.validate_permissions(profile, cwd)?;
        }
        Ok(profile)
    }
}
