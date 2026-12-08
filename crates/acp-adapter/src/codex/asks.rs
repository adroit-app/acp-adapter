//! What Codex asks the user, as the shared layer's questions, and the
//! answers as the app server takes them.
//!
//! Codex asks through server requests: approvals of a command, a file
//! change or more sandbox permissions, and questions a tool puts to the
//! user. Each is answered with the JSON-RPC result its method takes.

use crate::acp::v1::schema::{
    ContentBlock, PermissionOption, PermissionOptionKind, SessionId, ToolCallUpdate,
    ToolCallUpdateFields, ToolKind,
};
use crate::adapter::{Answer, ChoiceOption, ChoiceQuestion, Question};
use serde_json::{Value, json};

use crate::codex::items::strip_shell;

pub const COMMAND: &str = "item/commandExecution/requestApproval";
pub const FILE_CHANGE: &str = "item/fileChange/requestApproval";
pub const PERMISSIONS: &str = "item/permissions/requestApproval";
pub const FORM: &str = "mcpServer/elicitation/request";
pub const USER_INPUT: &str = "item/tool/requestUserInput";

/// Whether acp-adapter asks the user what a server request with `method`
/// asks.
pub fn answers(method: &str) -> bool {
    matches!(
        method,
        COMMAND | FILE_CHANGE | PERMISSIONS | USER_INPUT | FORM
    )
}

fn options() -> Vec<PermissionOption> {
    vec![
        PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
        PermissionOption::new(
            "allow-always",
            "Always allow",
            PermissionOptionKind::AllowAlways,
        ),
        PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
    ]
}

fn reason(params: &Value) -> Option<Vec<crate::acp::v1::schema::ToolCallContent>> {
    params["reason"]
        .as_str()
        .filter(|reason| !reason.is_empty())
        .map(|reason| vec![ContentBlock::from(reason.to_string()).into()])
}

/// The question a server request asks, on `session`. `title` is the title
/// of the tool call the request is about, when it already showed.
pub fn question(
    method: &str,
    params: &Value,
    session: SessionId,
    title: Option<String>,
) -> Option<Question> {
    let item = params["itemId"].as_str().unwrap_or_default().to_string();
    match method {
        FORM if params["mode"] == "form"
            || params["mode"] == "openai/form"
            || params["mode"] == "openaiForm" =>
        {
            let request = serde_json::from_value(json!({ "sessionId": session.0, "mode": "form", "message": params["message"], "requestedSchema": params["requestedSchema"] })).ok()?;
            Some(Question::Form { session, request })
        }
        COMMAND => {
            let network = &params["networkApprovalContext"];
            let title = match network["host"].as_str() {
                Some(host) => format!(
                    "Allow {} access to {host}",
                    network["protocol"].as_str().unwrap_or("network")
                ),
                None => params["command"]
                    .as_str()
                    .map(strip_shell)
                    .or(title)
                    .unwrap_or_else(|| "Run a command".to_string()),
            };
            let fields = ToolCallUpdateFields::new()
                .title(title)
                .kind(ToolKind::Execute)
                .content(reason(params))
                .raw_input(json!({
                    "command": params["command"].as_str().map(strip_shell),
                    "cwd": params["cwd"],
                    "reason": params["reason"],
                    "network": network,
                }));
            Some(Question::Permission {
                session,
                tool_call: ToolCallUpdate::new(item, fields),
                options: options(),
                rule: None,
            })
        }
        FILE_CHANGE => {
            let fields = ToolCallUpdateFields::new()
                .title(title.unwrap_or_else(|| "Change files".to_string()))
                .kind(ToolKind::Edit)
                .content(reason(params))
                .raw_input(json!({ "reason": params["reason"], "grantRoot": params["grantRoot"] }));
            Some(Question::Permission {
                session,
                tool_call: ToolCallUpdate::new(item, fields),
                options: options(),
                rule: None,
            })
        }
        PERMISSIONS => {
            let fields = ToolCallUpdateFields::new()
                .title("Allow more access".to_string())
                .kind(ToolKind::Other)
                .content(reason(params))
                .raw_input(json!({ "permissions": params["permissions"], "cwd": params["cwd"] }));
            Some(Question::Permission {
                session,
                tool_call: ToolCallUpdate::new(item, fields),
                options: options(),
                rule: None,
            })
        }
        USER_INPUT => {
            let questions: Vec<ChoiceQuestion> = params["questions"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|question| ChoiceQuestion {
                    question: question["question"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    header: question["header"]
                        .as_str()
                        .filter(|header| !header.is_empty())
                        .map(str::to_string),
                    options: question["options"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|option| ChoiceOption {
                            label: option["label"].as_str().unwrap_or_default().to_string(),
                            description: option["description"]
                                .as_str()
                                .filter(|description| !description.is_empty())
                                .map(str::to_string),
                        })
                        .collect(),
                    multiple: false,
                })
                .collect();
            let title = questions
                .first()
                .map(|question| question.question.clone())
                .unwrap_or_else(|| "Ask the user".to_string());
            let fields = ToolCallUpdateFields::new()
                .title(title)
                .kind(ToolKind::Think)
                .raw_input(json!({ "questions": params["questions"] }));
            Some(Question::Choice {
                session,
                tool_call: ToolCallUpdate::new(item, fields),
                questions,
            })
        }
        _ => None,
    }
}

/// Nonblocking questions are delivered as agent messages, with no server
/// request waiting for a result. Their answers become ordinary user input.
pub fn async_question(item: &Value, session: SessionId) -> Option<Question> {
    let raw = item["questions"]
        .as_array()
        .filter(|questions| !questions.is_empty())?;
    if item["delivery"] != "async" {
        return None;
    }
    let questions: Vec<ChoiceQuestion> = raw
        .iter()
        .map(|question| ChoiceQuestion {
            question: question["title"].as_str().unwrap_or_default().to_string(),
            header: None,
            options: question["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|label| ChoiceOption {
                    label: label.to_string(),
                    description: None,
                })
                .collect(),
            multiple: false,
        })
        .collect();
    let raw_questions: Vec<Value> = questions.iter().map(|question| json!({
        "question": question.question, "options": question.options.iter().map(|option| json!({ "label": option.label })).collect::<Vec<_>>()
    })).collect();
    let tool_call = ToolCallUpdate::new(
        item["id"].as_str().unwrap_or_default().to_string(),
        ToolCallUpdateFields::new()
            .title(questions[0].question.clone())
            .kind(ToolKind::Think)
            .raw_input(json!({ "questions": raw_questions })),
    );
    Some(Question::Prompt {
        session,
        tool_call,
        questions,
    })
}

/// The result answering a server request with `method` and `params`.
pub fn reply(method: &str, params: &Value, answer: &Answer) -> Value {
    match method {
        FORM => match answer {
            Answer::Form { response } => {
                serde_json::to_value(response).unwrap_or_else(|_| json!({ "action": "cancel" }))
            }
            _ => json!({ "action": "cancel" }),
        },
        COMMAND | FILE_CHANGE => {
            let decision = match answer {
                Answer::Selected { option } if option == "allow" => "accept",
                Answer::Selected { option } if option == "allow-always" => "acceptForSession",
                Answer::Selected { .. } | Answer::Chosen { .. } | Answer::Form { .. } => "decline",
                // Withdrawn, as when the turn is cancelled: Codex stops the
                // turn rather than going on without it.
                Answer::Cancelled => "cancel",
            };
            json!({ "decision": decision })
        }
        PERMISSIONS => match answer {
            Answer::Selected { option } if option.starts_with("allow") => json!({
                "permissions": params["permissions"],
                "scope": if option == "allow-always" { "session" } else { "turn" },
            }),
            _ => json!({ "permissions": {} }),
        },
        USER_INPUT => {
            let mut answers = serde_json::Map::new();
            if let Answer::Chosen { answers: chosen } = answer {
                for (question, labels) in params["questions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .zip(chosen)
                {
                    if let Some(id) = question["id"].as_str() {
                        answers.insert(id.to_string(), json!({ "answers": labels }));
                    }
                }
            }
            json!({ "answers": answers })
        }
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn selected(option: &str) -> Answer {
        Answer::Selected {
            option: option.into(),
        }
    }

    #[test]
    fn a_command_approval_asks_allow_always_allow_or_reject_titled_by_the_command() {
        let params = json!({ "threadId": "t", "turnId": "u", "itemId": "call-1", "startedAtMs": 1,
            "command": "/bin/zsh -lc 'cargo publish'", "cwd": "/work", "reason": "needs network" });
        let Some(Question::Permission {
            tool_call, options, ..
        }) = question(COMMAND, &params, SessionId::new("s"), None)
        else {
            panic!("a permission");
        };
        assert_eq!(tool_call.tool_call_id.0.as_ref(), "call-1");
        assert_eq!(tool_call.fields.title.as_deref(), Some("cargo publish"));
        let ids: Vec<String> = options
            .iter()
            .map(|option| option.option_id.0.to_string())
            .collect();
        assert_eq!(ids, ["allow", "allow-always", "reject"]);
    }

    #[test]
    fn each_answer_to_an_approval_is_codex_s_decision() {
        for (answer, decision) in [
            (selected("allow"), "accept"),
            (selected("allow-always"), "acceptForSession"),
            (selected("reject"), "decline"),
            (Answer::Cancelled, "cancel"),
        ] {
            assert_eq!(
                reply(COMMAND, &json!({}), &answer),
                json!({ "decision": decision })
            );
            assert_eq!(
                reply(FILE_CHANGE, &json!({}), &answer),
                json!({ "decision": decision })
            );
        }
    }

    #[test]
    fn a_file_change_approval_keeps_the_title_its_call_showed() {
        let params = json!({ "itemId": "call-2", "reason": "outside the workspace" });
        let Some(Question::Permission { tool_call, .. }) = question(
            FILE_CHANGE,
            &params,
            SessionId::new("s"),
            Some("Edit /etc/hosts".into()),
        ) else {
            panic!("a permission");
        };
        assert_eq!(tool_call.fields.title.as_deref(), Some("Edit /etc/hosts"));
        assert_eq!(tool_call.fields.kind, Some(ToolKind::Edit));
    }

    #[test]
    fn more_permissions_are_granted_as_asked_for_the_turn_or_the_session_or_not_at_all() {
        let params = json!({ "itemId": "i", "cwd": "/work", "permissions": { "network": { "enabled": true } } });
        assert_eq!(
            reply(PERMISSIONS, &params, &selected("allow")),
            json!({ "permissions": { "network": { "enabled": true } }, "scope": "turn" })
        );
        assert_eq!(
            reply(PERMISSIONS, &params, &selected("allow-always"))["scope"],
            "session"
        );
        assert_eq!(
            reply(PERMISSIONS, &params, &selected("reject")),
            json!({ "permissions": {} })
        );
    }

    #[test]
    fn a_tool_s_questions_are_a_choice_answered_by_question_id() {
        let params = json!({ "itemId": "call-3", "isBlocking": true, "questions": [
            { "id": "env", "header": "Target", "question": "Where to deploy?",
              "options": [{ "label": "staging", "description": "safe" }, { "label": "production", "description": "" }] },
        ] });
        let Some(Question::Choice {
            questions,
            tool_call,
            ..
        }) = question(USER_INPUT, &params, SessionId::new("s"), None)
        else {
            panic!("a choice");
        };
        assert_eq!(tool_call.fields.title.as_deref(), Some("Where to deploy?"));
        assert_eq!(questions[0].header.as_deref(), Some("Target"));
        assert_eq!(questions[0].options[0].description.as_deref(), Some("safe"));
        assert_eq!(questions[0].options[1].description, None);
        assert_eq!(
            reply(
                USER_INPUT,
                &params,
                &Answer::Chosen {
                    answers: vec![vec!["staging".into()]]
                }
            ),
            json!({ "answers": { "env": { "answers": ["staging"] } } })
        );
        assert_eq!(
            reply(USER_INPUT, &params, &Answer::Cancelled),
            json!({ "answers": {} })
        );
    }
}

#[cfg(test)]
mod form_tests {
    use super::*;
    #[test]
    fn mcp_forms_keep_the_schema_and_answer_content() {
        let params = json!({ "threadId": "s", "serverName": "docs", "mode": "form", "message": "Name?",
            "requestedSchema": { "type": "object", "properties": { "name": { "type": "string" } } } });
        let Some(Question::Form { request, .. }) = question(
            "mcpServer/elicitation/request",
            &params,
            SessionId::new("s"),
            None,
        ) else {
            panic!("a form");
        };
        assert_eq!(request.message, "Name?");
        let answer = Answer::Form {
            response: serde_json::from_value(
                json!({ "action": "accept", "content": { "name": "Alice" } }),
            )
            .unwrap(),
        };
        assert_eq!(
            reply("mcpServer/elicitation/request", &params, &answer)["content"]["name"],
            "Alice"
        );
    }
}
