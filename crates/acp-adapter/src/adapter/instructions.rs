//! A session's standing instructions: text the client has the agent follow
//! for the whole session, given through the agent's own channel for it.
use crate::acp::v1::schema::Meta;
use serde::Serialize;
use serde_json::Value;

/// The `_meta.acpAdapter` key of a session's instructions on setup, and of
/// where the agent puts them in `initialize`.
pub const KEY: &str = "instructions";

/// Where an agent puts the instructions it is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    /// Added to the end of the agent's own system prompt.
    SystemPrompt,
    /// Given to the model as a developer message ahead of the conversation,
    /// apart from the user's messages.
    DeveloperMessage,
}

/// Reads the instructions of a setup request's `_meta`. Null, empty or blank
/// text is no instructions; anything but text is refused.
pub fn read(meta: Option<&Meta>) -> Result<Option<String>, crate::acp::Error> {
    match meta
        .and_then(|meta| meta.get(super::ext::META))
        .and_then(|meta| meta.get(KEY))
    {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.trim().is_empty() => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(crate::acp::Error::invalid_params()
            .data("_meta.acpAdapter.instructions must be a string")),
    }
}

/// Reads the instructions of a setup request for an agent that puts them
/// where `placement` says, refusing them for an agent that takes none.
pub(crate) fn accept(
    meta: Option<&Meta>,
    placement: Option<Placement>,
) -> Result<Option<String>, crate::acp::Error> {
    let instructions = read(meta)?;
    if instructions.is_some() && placement.is_none() {
        return Err(crate::acp::Error::invalid_params()
            .data("this agent does not take standing instructions"));
    }
    Ok(instructions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn meta(value: Value) -> Meta {
        serde_json::from_value(json!({ "acpAdapter": { "instructions": value }, "other": 1 }))
            .unwrap()
    }

    #[test]
    fn instructions_are_read_as_given_leaving_other_metadata_alone() {
        let given = "Keep your plan on the timeline.\n  Indented.";
        assert_eq!(read(Some(&meta(json!(given)))).unwrap(), Some(given.into()));
    }

    #[test]
    fn absent_null_and_blank_instructions_are_none() {
        assert_eq!(read(None).unwrap(), None);
        let unrelated: Meta = serde_json::from_value(json!({ "acpAdapter": {} })).unwrap();
        assert_eq!(read(Some(&unrelated)).unwrap(), None);
        for value in [json!(null), json!(""), json!("  \n")] {
            assert_eq!(read(Some(&meta(value))).unwrap(), None);
        }
    }

    #[test]
    fn instructions_other_than_text_are_refused() {
        for value in [
            json!(1),
            json!(true),
            json!(["a"]),
            json!({ "append": "a" }),
        ] {
            assert!(read(Some(&meta(value))).is_err());
        }
    }

    #[test]
    fn an_agent_without_a_placement_refuses_instructions_but_not_their_absence() {
        assert!(accept(Some(&meta(json!("a"))), None).is_err());
        assert_eq!(accept(Some(&meta(json!(""))), None).unwrap(), None);
        assert_eq!(
            accept(Some(&meta(json!("a"))), Some(Placement::SystemPrompt)).unwrap(),
            Some("a".into())
        );
    }

    #[test]
    fn placements_are_told_in_snake_case() {
        assert_eq!(json!(Placement::SystemPrompt), "system_prompt");
        assert_eq!(json!(Placement::DeveloperMessage), "developer_message");
    }
}
