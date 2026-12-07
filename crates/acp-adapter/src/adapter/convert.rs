//! v1 session updates as v2 has them. Translations speak v1's updates; the
//! v2 front hands them on in v2's shape.
//!
//! The shapes differ only in a few places, so the conversion works on the
//! wire form: `tool_call` becomes the first `tool_call_update`, `plan`
//! becomes a `plan_update` of one plan, and commands carry v2's `type`. A
//! chunk without a `messageId`, which v2 requires, has no v2 form.

use serde_json::{Value, json};

use crate::acp::v1::schema as v1;
use crate::acp::v2::schema as v2;

/// The id of the one plan an agent keeps, for v2's `plan_update`.
pub const PLAN_ID: &str = "plan";

/// `update` in v2's shape, or `None` when v2 has none for it.
pub fn update(update: &v1::SessionUpdate) -> Option<v2::SessionUpdate> {
    let mut value = serde_json::to_value(update).ok()?;
    match value["sessionUpdate"].as_str()? {
        "user_message_chunk" | "agent_message_chunk" | "agent_thought_chunk" => {
            value.get("messageId").filter(|id| id.is_string())?;
        }
        "tool_call" => value["sessionUpdate"] = json!("tool_call_update"),
        "plan" => {
            value = json!({
                "sessionUpdate": "plan_update",
                "plan": { "type": "items", "planId": PLAN_ID, "entries": value["entries"] },
            });
        }
        "available_commands_update" => {
            if let Some(commands) = value["availableCommands"].as_array_mut() {
                for command in commands {
                    command["type"] = json!("command");
                    // v2 names the kind of input a command takes.
                    if command["input"].is_object() {
                        command["input"]["type"] = json!("text");
                    }
                }
            }
        }
        "config_option_update" => {
            let options = value["configOptions"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            value["configOptions"] = options.into_iter().map(config_option_json).collect();
        }
        _ => {}
    }
    serde_json::from_value(value).ok()
}

/// v1 config options as v2's; any v2 cannot read is left out.
pub fn config_options(options: &[v1::SessionConfigOption]) -> Vec<v2::SessionConfigOption> {
    options
        .iter()
        .filter_map(|option| from_json(config_option_json(serde_json::to_value(option).ok()?)))
        .collect()
}

/// A config option's wire form in v2's shape, which names its id `configId`.
fn config_option_json(mut option: Value) -> Value {
    if let Some(id) = option
        .as_object_mut()
        .and_then(|option| option.remove("id"))
    {
        option["configId"] = id;
    }
    option
}

/// A v1 tool call update as v2's, for the subject of a permission request.
pub fn tool_call(update: &v1::ToolCallUpdate) -> Option<v2::ToolCallUpdate> {
    serde_json::from_value(serde_json::to_value(update).ok()?).ok()
}

/// Reads a v2 value through its wire form, for shapes acp-adapter builds as
/// JSON.
pub fn from_json<T: serde::de::DeserializeOwned>(value: Value) -> Option<T> {
    serde_json::from_value(value).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::v1::schema::{
        AvailableCommand, AvailableCommandsUpdate, ContentChunk, MessageId, Plan, PlanEntry,
        PlanEntryPriority, PlanEntryStatus, ToolCall, ToolKind,
    };

    fn kind(update: &v2::SessionUpdate) -> String {
        serde_json::to_value(update).unwrap()["sessionUpdate"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn a_chunk_keeps_its_message_and_one_without_has_no_v2_form() {
        let named = v1::SessionUpdate::AgentMessageChunk(
            ContentChunk::new("hi".to_string().into()).message_id(MessageId::new("m1")),
        );
        let converted = update(&named).expect("named");
        assert_eq!(kind(&converted), "agent_message_chunk");
        assert_eq!(serde_json::to_value(&converted).unwrap()["messageId"], "m1");
        let unnamed =
            v1::SessionUpdate::AgentMessageChunk(ContentChunk::new("hi".to_string().into()));
        assert!(update(&unnamed).is_none());
    }

    #[test]
    fn a_new_tool_call_is_v2_s_first_tool_call_update() {
        let call =
            v1::SessionUpdate::ToolCall(ToolCall::new("t1", "Read a.rs").kind(ToolKind::Read));
        let converted = update(&call).expect("converted");
        assert_eq!(kind(&converted), "tool_call_update");
        let value = serde_json::to_value(&converted).unwrap();
        assert_eq!(value["toolCallId"], "t1");
        assert_eq!(value["title"], "Read a.rs");
        assert_eq!(value["kind"], "read");
    }

    #[test]
    fn a_plan_is_the_one_plan_s_update() {
        let plan = v1::SessionUpdate::Plan(Plan::new(vec![PlanEntry::new(
            "test",
            PlanEntryPriority::Medium,
            PlanEntryStatus::Pending,
        )]));
        let value = serde_json::to_value(update(&plan).expect("converted")).unwrap();
        assert_eq!(value["sessionUpdate"], "plan_update");
        assert_eq!(value["plan"]["planId"], PLAN_ID);
        assert_eq!(value["plan"]["entries"][0]["content"], "test");
    }

    fn model() -> Value {
        json!({ "id": "model", "name": "Model", "category": "model", "type": "select",
            "currentValue": "small", "options": [{ "value": "small", "name": "Small" }] })
    }

    #[test]
    fn a_config_option_is_named_by_v2_s_config_id() {
        let option: v1::SessionConfigOption = serde_json::from_value(model()).unwrap();
        let value = serde_json::to_value(config_options(&[option])).unwrap();
        assert_eq!(value[0]["configId"], "model");
        assert_eq!(value[0]["currentValue"], "small");
        assert!(value[0].get("id").is_none());
        let update: v1::SessionUpdate = serde_json::from_value(
            json!({ "sessionUpdate": "config_option_update", "configOptions": [model()] }),
        )
        .unwrap();
        let value = serde_json::to_value(update_v2(&update)).unwrap();
        assert_eq!(value["configOptions"][0]["configId"], "model");
    }

    fn update_v2(update: &v1::SessionUpdate) -> v2::SessionUpdate {
        super::update(update).expect("converted")
    }

    #[test]
    fn commands_carry_v2_s_type() {
        let commands =
            v1::SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(vec![
                AvailableCommand::new("review", ""),
                AvailableCommand::new("compact", "Free up context").input(
                    crate::acp::v1::schema::AvailableCommandInput::Unstructured(
                        crate::acp::v1::schema::UnstructuredCommandInput::new("<instructions>"),
                    ),
                ),
            ]));
        let value = serde_json::to_value(update(&commands).expect("converted")).unwrap();
        assert_eq!(value["availableCommands"][0]["type"], "command");
        assert_eq!(value["availableCommands"][0]["name"], "review");
        assert_eq!(value["availableCommands"][1]["input"]["type"], "text");
        assert_eq!(
            value["availableCommands"][1]["input"]["hint"],
            "<instructions>"
        );
    }

    #[test]
    fn a_compaction_and_its_summary_keep_their_shape() {
        let compaction = v1::SessionUpdate::CompactionUpdate(
            v1::CompactionUpdate::new("c1", v1::CompactionStatus::Completed)
                .summary(vec!["summary".to_string().into()]),
        );
        assert_eq!(
            serde_json::to_value(update(&compaction).expect("converted")).unwrap(),
            json!({
                "sessionUpdate": "compaction_update",
                "compactionId": "c1",
                "status": "completed",
                "summary": [{ "type": "text", "text": "summary" }],
            })
        );
        let chunk = v1::SessionUpdate::CompactionSummaryChunk(v1::CompactionSummaryChunk::new(
            "c1",
            "more".to_string().into(),
        ));
        assert_eq!(
            serde_json::to_value(update(&chunk).expect("converted")).unwrap(),
            json!({
                "sessionUpdate": "compaction_summary_chunk",
                "compactionId": "c1",
                "content": { "type": "text", "text": "more" },
            })
        );
    }
}
