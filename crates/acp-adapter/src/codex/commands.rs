//! Codex's slash commands: the built-in ones the app server can run, and
//! its skills.
//!
//! Codex's own built-in commands belong to its terminal interface; the app
//! server has operations behind only some of them, and those are the ones
//! offered: compacting the thread and reviewing changes. Their names and
//! inputs follow Codex's terminal commands.

use crate::acp::v1::schema::{
    AvailableCommand, AvailableCommandInput, ContentBlock, UnstructuredCommandInput,
};
use serde_json::{Value, json};

/// A skill the app server listed.
#[derive(Clone, Debug, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub path: String,
}

/// What a prompt asks Codex to run.
#[derive(Clone, Debug, PartialEq)]
pub enum Run {
    /// An ordinary turn.
    Turn,
    /// Compact the thread.
    Compact,
    /// Review changes: the review target.
    Review(Value),
    /// A turn that uses a skill, with the text that follows its name.
    Skill { skill: Skill, rest: String },
}

fn command(name: &str, description: &str, hint: Option<&str>) -> AvailableCommand {
    AvailableCommand::new(name, description).input(
        hint.map(|hint| AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(hint))),
    )
}

/// The built-in commands the app server can run.
pub fn built_in() -> Vec<AvailableCommand> {
    vec![
        command(
            "compact",
            "Summarize the conversation to free up context",
            None,
        ),
        command(
            "review",
            "Review uncommitted changes, or review with your own instructions",
            Some("[instructions]"),
        ),
        command(
            "review-branch",
            "Review the changes against a base branch",
            Some("<branch>"),
        ),
        command("review-commit", "Review a commit", Some("<commit>")),
    ]
}

/// The skills a `skills/list` response lists, enabled ones only.
pub fn skills(response: &Value) -> Vec<Skill> {
    response["data"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|entry| entry["skills"].as_array().into_iter().flatten())
        .filter(|skill| skill["enabled"] != false)
        .filter_map(|skill| {
            Some(Skill {
                name: skill["name"].as_str()?.to_string(),
                description: skill["shortDescription"]
                    .as_str()
                    .filter(|text| !text.is_empty())
                    .or(skill["description"].as_str())
                    .unwrap_or_default()
                    .to_string(),
                path: skill["path"].as_str()?.to_string(),
            })
        })
        .collect()
}

/// The commands offered: the built-in ones, then the skills.
pub fn available(skills: &[Skill]) -> Vec<AvailableCommand> {
    let mut commands = built_in();
    commands.extend(
        skills
            .iter()
            .filter(|skill| !commands_named(&skill.name))
            .map(|skill| command(&skill.name, &skill.description, None)),
    );
    commands
}

fn commands_named(name: &str) -> bool {
    matches!(
        name,
        "compact" | "review" | "review-branch" | "review-commit"
    )
}

/// What a prompt runs: a command when its first block is text that starts
/// with `/name`.
pub fn run(prompt: &[ContentBlock], skills: &[Skill]) -> Run {
    let Some(ContentBlock::Text(first)) = prompt.first() else {
        return Run::Turn;
    };
    let Some(text) = first.text.trim_start().strip_prefix('/') else {
        return Run::Turn;
    };
    let (name, rest) = text
        .split_once(char::is_whitespace)
        .map_or((text, ""), |(name, rest)| (name, rest.trim()));
    match name {
        "compact" => Run::Compact,
        "review" if rest.is_empty() => Run::Review(json!({ "type": "uncommittedChanges" })),
        "review" => Run::Review(json!({ "type": "custom", "instructions": rest })),
        "review-branch" if !rest.is_empty() => {
            Run::Review(json!({ "type": "baseBranch", "branch": rest }))
        }
        "review-commit" if !rest.is_empty() => {
            Run::Review(json!({ "type": "commit", "sha": rest, "title": null }))
        }
        _ => match skills.iter().find(|skill| skill.name == name) {
            Some(skill) => Run::Skill {
                skill: skill.clone(),
                rest: rest.to_string(),
            },
            None => Run::Turn,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn deploy() -> Skill {
        Skill {
            name: "deploy".into(),
            description: "Deploy the app".into(),
            path: "/skills/deploy/SKILL.md".into(),
        }
    }

    fn text(text: &str) -> Vec<ContentBlock> {
        vec![ContentBlock::from(text.to_string())]
    }

    #[test]
    fn the_enabled_skills_are_read_from_the_listing_with_their_short_description() {
        let listed = json!({ "data": [{ "cwd": "/work", "errors": [], "skills": [
            { "name": "deploy", "description": "Deploys the app to an environment", "shortDescription": "Deploy the app",
              "enabled": true, "path": "/skills/deploy/SKILL.md", "scope": "repo" },
            { "name": "off", "description": "Off", "enabled": false, "path": "/skills/off/SKILL.md", "scope": "user" },
        ] }] });
        assert_eq!(skills(&listed), [deploy()]);
    }

    #[test]
    fn the_built_in_commands_come_first_with_their_input_then_the_skills() {
        let commands = available(&[deploy()]);
        let names: Vec<&str> = commands
            .iter()
            .map(|command| command.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "compact",
                "review",
                "review-branch",
                "review-commit",
                "deploy"
            ]
        );
        assert!(commands[2].input.is_some());
        assert_eq!(commands[4].description, "Deploy the app");
    }

    #[test]
    fn each_built_in_command_runs_its_operation() {
        assert_eq!(run(&text("/compact"), &[]), Run::Compact);
        assert_eq!(
            run(&text("/review"), &[]),
            Run::Review(json!({ "type": "uncommittedChanges" }))
        );
        assert_eq!(
            run(&text("/review focus on errors"), &[]),
            Run::Review(json!({ "type": "custom", "instructions": "focus on errors" }))
        );
        assert_eq!(
            run(&text("/review-branch main"), &[]),
            Run::Review(json!({ "type": "baseBranch", "branch": "main" }))
        );
        assert_eq!(
            run(&text("/review-commit abc123"), &[]),
            Run::Review(json!({ "type": "commit", "sha": "abc123", "title": null }))
        );
    }

    #[test]
    fn a_skill_s_name_runs_a_turn_with_the_skill_and_the_rest_of_the_text() {
        assert_eq!(
            run(&text("/deploy to staging"), &[deploy()]),
            Run::Skill {
                skill: deploy(),
                rest: "to staging".into()
            }
        );
    }

    #[test]
    fn anything_else_is_an_ordinary_turn() {
        for prompt in ["fix it", "/unknown x", "/review-branch", "path /a/b"] {
            assert_eq!(run(&text(prompt), &[deploy()]), Run::Turn, "{prompt}");
        }
    }
}
