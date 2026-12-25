//! Which ACP acp-adapter speaks.
//!
//! ACP v2 is still in Preview, so "v2" alone does not say what goes on the
//! wire. The revision does: it is the version of the schema crate that
//! defines the messages, pinned exactly through the SDK. Two programs with
//! the same revision speak the same v2; a program that also reads the
//! previous revision can talk to one built before an update.

use serde_json::{Value, json};

/// The version of `agent-client-protocol` acp-adapter is built with.
pub const SDK_VERSION: &str = "5.10.0";

/// The version of `agent-client-protocol-schema` the SDK pins, which defines
/// the messages of both protocol versions.
pub const SCHEMA_VERSION: &str = "1.26.1";

/// What acp-adapter speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcpRevision {
    /// The ACP protocol versions served, highest first.
    pub protocols: &'static [u16],
    /// The revision of v2, when v2 is served: the schema version.
    pub v2: Option<&'static str>,
    pub sdk: &'static str,
}

/// What this build of acp-adapter speaks.
pub const fn acp_revision() -> AcpRevision {
    #[cfg(feature = "v2")]
    {
        AcpRevision {
            protocols: &[2, 1],
            v2: Some(SCHEMA_VERSION),
            sdk: SDK_VERSION,
        }
    }
    #[cfg(not(feature = "v2"))]
    {
        AcpRevision {
            protocols: &[1],
            v2: None,
            sdk: SDK_VERSION,
        }
    }
}

impl AcpRevision {
    /// The revision as `initialize` responses carry it under
    /// `_meta.acpAdapter.acp`.
    pub fn to_json(&self) -> Value {
        let mut acp = json!({ "protocols": self.protocols, "sdk": self.sdk });
        if let Some(v2) = self.v2 {
            acp["v2Revision"] = json!(v2);
        }
        acp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The version of `name` that `Cargo.lock` resolved.
    fn locked(name: &str) -> String {
        let lock = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock"),
        )
        .unwrap();
        let mut lines = lock.lines();
        while let Some(line) = lines.next() {
            if line == format!("name = \"{name}\"") {
                let version = lines.next().unwrap();
                return version
                    .trim_start_matches("version = \"")
                    .trim_end_matches('"')
                    .to_string();
            }
        }
        panic!("{name} is not in Cargo.lock")
    }

    #[test]
    fn the_stated_versions_are_the_ones_built_with() {
        assert_eq!(SDK_VERSION, locked("agent-client-protocol"));
        assert_eq!(SCHEMA_VERSION, locked("agent-client-protocol-schema"));
    }

    #[test]
    fn the_revision_names_the_protocols_and_the_schema() {
        let json = acp_revision().to_json();
        assert_eq!(json["sdk"], SDK_VERSION);
        assert!(json["protocols"].as_array().unwrap().contains(&json!(1)));
        #[cfg(feature = "v2")]
        assert_eq!(json["v2Revision"], SCHEMA_VERSION);
    }
}
