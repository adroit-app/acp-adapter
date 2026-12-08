//! Antigravity CLI through its official ACP server and the shared adapter.

use std::ffi::OsString;

use crate::adapter::Adapter;
use crate::wrap::{self, WrapBackend, WrapConfig};

/// Runs `agy acp`, followed by the given Antigravity arguments.
/// Set the returned configuration's program and environment to choose
/// another executable or account.
pub fn config<I, S>(args: I) -> WrapConfig
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    WrapConfig::new(
        "agy",
        std::iter::once(OsString::from("acp")).chain(args.into_iter().map(Into::into)),
    )
}

/// The ACP Agent for the Antigravity CLI the configuration runs.
pub async fn adapter(config: WrapConfig) -> Result<Adapter<WrapBackend>, crate::acp::Error> {
    wrap::adapter(config).await
}
