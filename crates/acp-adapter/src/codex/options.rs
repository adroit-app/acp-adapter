//! The config options a Codex session offers — its model and its reasoning
//! effort — as Codex's app server says them. No IO.

use crate::acp::v1::schema::{
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOption,
};
use serde_json::Value;

/// The config option that picks the model.
pub const MODEL: &str = "model";

/// The config option that picks the reasoning effort.
pub const THOUGHT_LEVEL: &str = "thought_level";

/// One model `model/list` lists.
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    /// The model's id, as `turn/start` takes it.
    value: String,
    name: String,
    description: Option<String>,
    /// The efforts it takes, each with what it is for.
    efforts: Vec<(String, Option<String>)>,
    default_effort: Option<String>,
}

/// The models one page of `model/list` lists.
pub fn page(result: &Value) -> Vec<Model> {
    result["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| model["hidden"] != true)
        .filter_map(|model| {
            let value = model["model"].as_str().or(model["id"].as_str())?;
            Some(Model {
                value: value.to_string(),
                name: model["displayName"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .unwrap_or(value)
                    .to_string(),
                description: text(&model["description"]),
                efforts: model["supportedReasoningEfforts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|effort| {
                        Some((
                            effort["reasoningEffort"].as_str()?.to_string(),
                            text(&effort["description"]),
                        ))
                    })
                    .collect(),
                default_effort: model["defaultReasoningEffort"].as_str().map(str::to_string),
            })
        })
        .collect()
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// What became of the reasoning effort when the client chose a model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffortAfter {
    /// The model takes the effort the thread has, or Codex did not say.
    Kept,
    /// The model does not take it: its default, which turns now set.
    Moved(String),
    /// The model takes no effort, so turns set none.
    Dropped,
}

/// What a session knows of Codex's model and reasoning effort.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The models Codex listed; none until it did.
    models: Vec<Model>,
    /// The thread's model.
    model: Option<String>,
    /// The thread's reasoning effort; the model's default when Codex names
    /// none.
    effort: Option<String>,
}

impl Options {
    /// The model and effort Codex opened the thread with.
    pub fn opened(&mut self, model: Option<&str>, effort: Option<&str>) {
        self.model = model.filter(|model| !model.is_empty()).map(str::to_string);
        self.effort = effort.map(str::to_string);
    }

    /// The models Codex listed.
    pub fn listed(&mut self, models: Vec<Model>) {
        self.models = models;
    }

    fn row(&self, model: &str) -> Option<&Model> {
        self.models.iter().find(|row| row.value == model)
    }

    /// The client chose `model`, and what became of the effort: kept when
    /// the model takes it, moved to the model's default when it does not,
    /// and dropped when the model takes no effort at all.
    pub fn choose_model(&mut self, model: &str) -> EffortAfter {
        self.model = Some(model.to_string());
        let Some(row) = self.row(model) else {
            return EffortAfter::Kept;
        };
        if row.efforts.is_empty() {
            self.effort = None;
            return EffortAfter::Dropped;
        }
        let takes = |effort: &String| row.efforts.iter().any(|(taken, _)| taken == effort);
        if self.effort.as_ref().is_some_and(takes) {
            return EffortAfter::Kept;
        }
        let Some(effort) = row.default_effort.clone() else {
            return EffortAfter::Kept;
        };
        self.effort = Some(effort.clone());
        EffortAfter::Moved(effort)
    }

    /// The client chose `effort`.
    pub fn choose_effort(&mut self, effort: &str) {
        self.effort = Some(effort.to_string());
    }

    /// The config options as they now stand: the model, once Codex named
    /// it, and the effort when the model takes a choice of them.
    pub fn offered(&self) -> Vec<SessionConfigOption> {
        let Some(model) = &self.model else {
            return Vec::new();
        };
        let mut models: Vec<SessionConfigSelectOption> = self
            .models
            .iter()
            .map(|row| {
                SessionConfigSelectOption::new(row.value.clone(), row.name.clone())
                    .description(row.description.clone())
            })
            .collect();
        let row = self.row(model);
        if row.is_none() {
            models.push(SessionConfigSelectOption::new(model.clone(), model.clone()));
        }
        let mut options = vec![
            SessionConfigOption::select(MODEL, "Model", model.clone(), models)
                .category(SessionConfigOptionCategory::Model),
        ];
        let effort = self
            .effort
            .clone()
            .or_else(|| row.and_then(|row| row.default_effort.clone()));
        let mut efforts: Vec<(String, Option<String>)> =
            row.map(|row| row.efforts.clone()).unwrap_or_default();
        if let Some(effort) = &effort
            && !efforts.iter().any(|(value, _)| value == effort)
            && (row.is_none() || !efforts.is_empty())
        {
            efforts.push((effort.clone(), None));
        }
        if let Some(effort) = effort
            && !efforts.is_empty()
        {
            options.push(
                SessionConfigOption::select(
                    THOUGHT_LEVEL,
                    "Reasoning effort",
                    effort,
                    efforts
                        .into_iter()
                        .map(|(value, description)| {
                            SessionConfigSelectOption::new(value.clone(), value)
                                .description(description)
                        })
                        .collect::<Vec<_>>(),
                )
                .category(SessionConfigOptionCategory::ThoughtLevel),
            );
        }
        options
    }
}

/// Resolve startup choices from the native configuration and retained thread.
#[cfg(feature = "session-options")]
pub fn for_setup(
    config: &Value,
    catalog: &Value,
    saved: Option<&Value>,
    override_model: Option<&str>,
) -> Result<Vec<SessionConfigOption>, String> {
    let configured = &config["config"];
    let (model, effort) = if let Some(model) = override_model {
        (Some(model), configured["model_reasoning_effort"].as_str())
    } else if let Some(saved) = saved {
        let model = saved["thread"]["model"]
            .as_str()
            .filter(|model| !model.is_empty())
            .ok_or("Codex did not report the retained thread's model")?;
        (Some(model), saved["thread"]["reasoningEffort"].as_str())
    } else {
        let model = configured["model"].as_str().or_else(|| {
            catalog["data"].as_array()?.iter().find_map(|row| {
                (row["isDefault"] == true && row["hidden"] != true)
                    .then(|| row["model"].as_str().or(row["id"].as_str()))
                    .flatten()
            })
        });
        (model, configured["model_reasoning_effort"].as_str())
    };
    let model = model
        .filter(|model| !model.is_empty())
        .ok_or("Codex did not report a default model")?;
    let mut options = Options::default();
    options.opened(Some(model), effort);
    options.listed(page(catalog));
    Ok(options.offered())
}

#[cfg(all(test, feature = "session-options"))]
mod startup_tests {
    use super::*;
    use serde_json::json;

    fn catalog() -> Value {
        json!({"data":[
            {"model":"native-large", "isDefault":true, "defaultReasoningEffort":"medium", "supportedReasoningEfforts":[{"reasoningEffort":"low"},{"reasoningEffort":"medium"},{"reasoningEffort":"high"}]},
            {"model":"native-small", "isDefault":false, "defaultReasoningEffort":"low", "supportedReasoningEfforts":[{"reasoningEffort":"low"}]}
        ]})
    }

    fn values(options: Vec<SessionConfigOption>) -> Vec<String> {
        options
            .iter()
            .map(|option| {
                serde_json::to_value(option).unwrap()["currentValue"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn startup_uses_the_configured_model_or_the_catalogs_default_without_guessing() {
        assert_eq!(
            values(for_setup(&json!({"config":{}}), &catalog(), None, None).unwrap()),
            ["native-large", "medium"]
        );
        assert_eq!(
            values(
                for_setup(
                    &json!({"config":{"model":"native-small", "model_reasoning_effort":"low"}}),
                    &catalog(),
                    None,
                    None
                )
                .unwrap()
            ),
            ["native-small", "low"]
        );
        assert!(for_setup(&json!({"config":{}}), &json!({"data":[]}), None, None).is_err());
    }

    #[test]
    fn resume_uses_the_threads_reported_values_instead_of_the_new_session_defaults() {
        let config = json!({"config":{"model":"native-large", "model_reasoning_effort":"high"}});
        let saved = json!({"thread":{"model":"native-small", "reasoningEffort":"low"}});
        assert_eq!(
            values(for_setup(&config, &catalog(), Some(&saved), None).unwrap()),
            ["native-small", "low"]
        );
        assert_eq!(
            values(for_setup(&config, &catalog(), Some(&saved), Some("native-large")).unwrap()),
            ["native-large", "high"]
        );
        assert!(
            for_setup(
                &config,
                &catalog(),
                Some(&json!({"thread":{"id":"old"}})),
                None
            )
            .is_err()
        );
    }
}
