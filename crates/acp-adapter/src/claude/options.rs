//! The config options a Claude Code session offers — its model, its effort
//! level and its permission mode — as Claude Code says them. No IO.

use crate::acp::v1::schema::{
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOption,
};
use serde_json::Value;

/// The config option that picks the model.
pub const MODEL: &str = "model";

/// The config option that picks the effort level.
pub const THOUGHT_LEVEL: &str = "thought_level";

/// The config option that picks the permission mode.
pub const MODE: &str = "mode";

/// The model, and the permission mode, Claude Code takes when given none.
const DEFAULT: &str = "default";

/// The models offered until Claude Code lists its own: the aliases every
/// Claude Code takes.
const ALIASES: [(&str, &str); 4] = [
    (DEFAULT, "Default"),
    ("opus", "Opus"),
    ("sonnet", "Sonnet"),
    ("haiku", "Haiku"),
];

/// The effort levels Claude Code's `--effort` takes, offered for a model
/// whose own levels Claude Code has not listed.
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Claude Code's permission modes. Claude Code does not list them; a mode it
/// cannot enter, it refuses with its reason.
const MODES: [(&str, &str); 5] = [
    (DEFAULT, "Default"),
    ("acceptEdits", "Accept edits"),
    ("plan", "Plan"),
    ("dontAsk", "Don't ask"),
    ("auto", "Auto"),
];

/// Offered only while Claude Code is in it: Claude Code enters it only when
/// started allowing it, which the adapter never does on its own.
const BYPASS: (&str, &str) = ("bypassPermissions", "Bypass permissions");

#[derive(Clone, Debug, PartialEq)]
struct Model {
    value: String,
    name: String,
    description: Option<String>,
    /// The model id an alias stands for, when Claude Code says it.
    resolved: Option<String>,
    /// The effort levels it takes, when Claude Code says them; empty for a
    /// model that takes none.
    efforts: Option<Vec<String>>,
}

impl Model {
    fn named(value: &str, name: &str) -> Self {
        Self {
            value: value.to_string(),
            name: name.to_string(),
            description: None,
            resolved: None,
            efforts: None,
        }
    }
}

/// What a session knows of Claude Code's model, effort level and permission
/// mode.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The models Claude Code listed; none until it did.
    models: Vec<Model>,
    /// The model the user chose, which Claude Code is started with; none
    /// for Claude Code's default.
    model: Option<String>,
    /// The model Claude Code said it runs.
    running: Option<String>,
    /// The effort level the user chose, which Claude Code is started with.
    effort: Option<String>,
    /// The effort level Claude Code said it runs at.
    applied_effort: Option<String>,
    /// The permission mode Claude Code is in, or is started with.
    mode: Option<String>,
}

impl Options {
    pub fn new(model: Option<String>, mode: Option<String>) -> Self {
        Self {
            model: model.filter(|model| model != DEFAULT),
            mode,
            ..Self::default()
        }
    }

    /// The model Claude Code is to be started with.
    pub fn model(&self) -> Option<String> {
        self.model.clone()
    }

    /// The effort level Claude Code is to be started with.
    pub fn effort(&self) -> Option<String> {
        self.effort.clone()
    }

    /// The permission mode Claude Code is to be started with.
    pub fn mode(&self) -> Option<String> {
        self.mode.clone()
    }

    /// The models Claude Code's `initialize` answer lists; those it shows
    /// but does not let the user pick are left out.
    pub fn listed(&mut self, models: &Value) {
        let models: Vec<Model> = models
            .as_array()
            .into_iter()
            .flatten()
            .filter(|model| model["disabled"] != true)
            .filter_map(|model| {
                let value = model["value"].as_str()?;
                let efforts = match (&model["supportsEffort"], &model["supportedEffortLevels"]) {
                    (Value::Bool(false), _) => Some(Vec::new()),
                    (_, Value::Array(levels)) => Some(
                        levels
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect(),
                    ),
                    _ => None,
                };
                Some(Model {
                    value: value.to_string(),
                    name: model["displayName"].as_str().unwrap_or(value).to_string(),
                    description: model["description"]
                        .as_str()
                        .filter(|text| !text.is_empty())
                        .map(str::to_string),
                    resolved: model["resolvedModel"].as_str().map(str::to_string),
                    efforts,
                })
            })
            .collect();
        if !models.is_empty() {
            self.models = models;
        }
    }

    /// Claude Code said which model it runs.
    pub fn running(&mut self, model: Option<&str>) {
        if let Some(model) = model.filter(|model| !model.is_empty()) {
            self.running = Some(model.to_string());
        }
    }

    /// Claude Code said which effort level it runs at; none for a model
    /// that takes none.
    pub fn applied_effort(&mut self, effort: Option<&str>) {
        self.applied_effort = effort.map(str::to_string);
        // A level the user chose that Claude Code moved, as for a model
        // that does not take it, restarts at the level it moved to.
        if self.effort.is_some() {
            self.effort = self.applied_effort.clone();
        }
    }

    /// Claude Code took `model` as the user's choice, and runs `running`.
    pub fn chose(&mut self, model: &str, running: Option<&str>) {
        self.model = Some(model.to_string()).filter(|model| model != DEFAULT);
        self.running = running.map(str::to_string);
    }

    /// Claude Code took `effort` as the user's choice.
    pub fn chose_effort(&mut self, effort: &str) {
        self.effort = Some(effort.to_string());
        self.applied_effort = Some(effort.to_string());
    }

    /// Claude Code is in permission mode `mode`.
    pub fn entered(&mut self, mode: &str) {
        if !mode.is_empty() {
            self.mode = Some(mode.to_string());
        }
    }

    /// The permission mode the user's settings start Claude Code in, when
    /// none was chosen.
    pub fn settled(&mut self, mode: Option<&str>) {
        if self.mode.is_none()
            && let Some(mode) = mode
        {
            self.entered(mode);
        }
    }

    /// The model shown as chosen: the user's choice, or else the one
    /// Claude Code runs, by the row that stands for it or names it.
    fn current_model(&self, rows: &[Model]) -> String {
        if let Some(model) = &self.model {
            return model.clone();
        }
        let Some(running) = &self.running else {
            return DEFAULT.to_string();
        };
        let resolves = |row: &&Model| row.resolved.as_deref() == Some(running.as_str());
        rows.iter()
            // An alias that names the model shows which model runs, which
            // `default` does not.
            .filter(|row| row.value != DEFAULT)
            .find(resolves)
            .or_else(|| rows.iter().find(|row| row.value == *running))
            .or_else(|| rows.iter().find(resolves))
            .map(|row| row.value.clone())
            .unwrap_or_else(|| running.clone())
    }

    /// The rows offered for the model: `default` named after the model it
    /// stands for, when another row names that model.
    fn model_rows(&self) -> Vec<Model> {
        if self.models.is_empty() {
            return ALIASES
                .iter()
                .map(|(value, name)| Model::named(value, name))
                .collect();
        }
        let mut rows = self.models.clone();
        let named = |resolved: &str| {
            self.models
                .iter()
                .find(|row| row.value != DEFAULT && row.resolved.as_deref() == Some(resolved))
                .map(|row| row.name.clone())
        };
        for row in &mut rows {
            if row.value == DEFAULT
                && let Some(name) = row.resolved.as_deref().and_then(named)
            {
                row.name = format!("Default ({name})");
            }
        }
        rows
    }

    /// The config options as they now stand.
    pub fn offered(&self) -> Vec<SessionConfigOption> {
        let mut models = self.model_rows();
        let model = self.current_model(&models);
        if !models.iter().any(|row| row.value == model) {
            models.push(Model::named(&model, &model));
        }
        let efforts = models
            .iter()
            .find(|row| row.value == model)
            .and_then(|row| row.efforts.clone());
        let mut modes: Vec<(String, String)> = MODES
            .iter()
            .map(|(value, name)| (value.to_string(), name.to_string()))
            .collect();
        let mode = self.mode.clone().unwrap_or_else(|| DEFAULT.to_string());
        if !modes.iter().any(|(value, _)| *value == mode) {
            let name = if mode == BYPASS.0 { BYPASS.1 } else { &mode };
            modes.push((mode.clone(), name.to_string()));
        }
        let mut options = vec![
            SessionConfigOption::select(
                MODEL,
                "Model",
                model.clone(),
                models
                    .into_iter()
                    .map(|row| {
                        SessionConfigSelectOption::new(row.value, row.name)
                            .description(row.description)
                    })
                    .collect::<Vec<_>>(),
            )
            .category(SessionConfigOptionCategory::Model),
        ];
        // An effort is offered once Claude Code said the one it runs at,
        // for a model that takes a choice of them.
        let effort = self.applied_effort.clone().or_else(|| self.effort.clone());
        let mut levels: Vec<String> =
            efforts.unwrap_or_else(|| EFFORTS.iter().map(|level| level.to_string()).collect());
        if let Some(effort) = effort
            && !levels.is_empty()
        {
            if !levels.contains(&effort) {
                levels.push(effort.clone());
            }
            options.push(
                SessionConfigOption::select(
                    THOUGHT_LEVEL,
                    "Effort",
                    effort,
                    levels
                        .into_iter()
                        .map(|level| SessionConfigSelectOption::new(level.clone(), level))
                        .collect::<Vec<_>>(),
                )
                .category(SessionConfigOptionCategory::ThoughtLevel),
            );
        }
        options.push(
            SessionConfigOption::select(
                MODE,
                "Mode",
                mode.clone(),
                modes
                    .into_iter()
                    .map(|(value, name)| SessionConfigSelectOption::new(value, name))
                    .collect::<Vec<_>>(),
            )
            .category(SessionConfigOptionCategory::Mode),
        );
        options
    }
}
