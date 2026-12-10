//! Optional native launch policy. Provider-specific custom data stays with its backend.
use crate::acp::v1::schema::Meta;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const KEY: &str = "permissions";

/// A native launch profile, independent of the client's ACP conversation types.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    #[default]
    Default,
    ReadOnly,
    Custom(Value),
}

impl Profile {
    /// The metadata sent on new or resumed setup; it grants no pending approval.
    pub fn meta(&self) -> Meta {
        Meta::from_iter([(super::ext::META.into(), serde_json::json!({KEY:self}))])
    }
}

/// Read only the recognized launch profile, leaving unrelated metadata alone.
pub fn read(meta: Option<&Meta>) -> Result<Option<Profile>, crate::acp::Error> {
    match meta
        .and_then(|meta| meta.get(super::ext::META))
        .and_then(|meta| meta.get(KEY))
    {
        None | Some(Value::Null) => Ok(None),
        Some(value) => serde_json::from_value(value.clone())
            .map(Some)
            .map_err(|_| {
                crate::acp::Error::invalid_params().data("invalid launch permission profile")
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn a_permission_profile_is_read_and_reported_without_retyping_custom_settings() {
        for profile in [
            Profile::Default,
            Profile::ReadOnly,
            Profile::Custom(
                json!({"agent":"claude","permission_mode":"plan","disallowed_tools":["Write"]}),
            ),
        ] {
            let meta: Meta = serde_json::from_value(
                json!({"acpAdapter":{"permissions":profile},"other":{"kept":17}}),
            )
            .unwrap();
            assert_eq!(read(Some(&meta)).unwrap(), Some(profile.clone()));
            assert_eq!(
                serde_json::to_value(profile.meta()).unwrap(),
                json!({"acpAdapter":{"permissions":profile}})
            );
            assert_eq!(meta["other"]["kept"], 17);
        }
    }
    #[test]
    fn absent_profiles_are_unchanged_and_malformed_profiles_cannot_become_defaults() {
        assert_eq!(read(None).unwrap(), None);
        for value in [
            Value::Null,
            json!({"other":true}),
            json!({"acpAdapter":{"permissions":null}}),
        ] {
            let meta = serde_json::from_value::<Option<Meta>>(value).unwrap();
            assert_eq!(read(meta.as_ref()).unwrap(), None);
        }
        for profile in [
            json!(true),
            json!(17),
            json!("unknown"),
            json!({"custom":{},"extra":true}),
        ] {
            let meta: Meta =
                serde_json::from_value(json!({"acpAdapter":{"permissions":profile}})).unwrap();
            assert!(read(Some(&meta)).is_err());
        }
    }
}
