//! What Claude Code is at while a block of its message streams: the thinking
//! it only counts, and the input of a tool call it has not made yet. No IO.

use std::path::Path;

use serde_json::{Value, json};

use crate::adapter::Doing;
use crate::claude::tools;

/// How long what only grew waits to be told again, in milliseconds.
const PACE: u64 = 1000;

/// A block streaming, and what the client was told of it.
#[derive(Debug)]
pub struct Block {
    /// Its index in its message.
    index: Option<u64>,
    doing: Doing,
    told: Doing,
    told_at: u64,
    input: Input,
}

impl Block {
    /// A block at `index` that began `now`, if it is one the client is told
    /// of.
    pub fn started(index: Option<u64>, block: &Value, now: u64) -> Option<Self> {
        let (doing, input) = match block["type"].as_str()? {
            "thinking" => (
                Doing::Thinking {
                    started_at: now,
                    tokens: None,
                },
                Input::default(),
            ),
            "tool_use" => {
                let name = block["name"].as_str()?;
                let doing = Doing::ToolInput {
                    name: name.to_string(),
                    kind: tools::describe(name, &Value::Null, Path::new("")).kind,
                    path: None,
                    lines: None,
                    started_at: now,
                };
                (doing, Input::new(tools::written_key(name)))
            }
            _ => return None,
        };
        Some(Self {
            index,
            told: doing.clone(),
            doing,
            told_at: now,
            input,
        })
    }

    pub fn is_at(&self, index: Option<u64>) -> bool {
        self.index == index
    }

    pub fn doing(&self) -> &Doing {
        &self.doing
    }

    /// Takes a delta of the block in, and gives what to tell the client, if
    /// it is time to.
    pub fn delta(&mut self, delta: &Value, cwd: &Path, now: u64) -> Option<Doing> {
        let mut at_once = false;
        match &mut self.doing {
            // Each delta estimates only what it adds.
            Doing::Thinking { tokens, .. } => {
                if let Some(more) = delta["estimated_tokens"].as_u64() {
                    *tokens = Some(tokens.unwrap_or(0) + more);
                }
            }
            Doing::ToolInput {
                name, path, lines, ..
            } => {
                for (key, value) in self.input.push(delta["partial_json"].as_str()?) {
                    if path.is_none() {
                        *path = tools::describe(name, &json!({ key: value }), cwd)
                            .locations
                            .pop()
                            .map(|location| location.path);
                        at_once |= path.is_some();
                    }
                }
                *lines = Some(self.input.lines).filter(|lines| *lines > 0);
            }
        }
        if self.doing == self.told || !(at_once || now.saturating_sub(self.told_at) >= PACE) {
            return None;
        }
        self.told = self.doing.clone();
        self.told_at = now;
        Some(self.doing.clone())
    }
}

/// A tool call's input, read as its JSON is written: a fragment may end
/// anywhere, inside an escape too.
#[derive(Debug, Default)]
struct Input {
    /// The key whose text's lines are counted.
    counted: Option<&'static str>,
    lines: u64,
    /// The key of the value being written.
    key: String,
    /// Whether a value comes next, after its key's colon.
    after_colon: bool,
    string: Option<Text>,
    /// The last string that was no key's value: a key, if a colon follows.
    candidate: String,
}

/// A JSON string being written.
#[derive(Debug)]
struct Text {
    role: Role,
    escape: Escape,
}

#[derive(Debug)]
enum Role {
    /// A key, or an item of an array; kept as JSON writes it.
    Key(String),
    /// The path of the file the call touches; kept as JSON writes it.
    Path(String),
    /// The text whose lines are counted, and whether its next character
    /// begins one.
    Counted {
        line_begins: bool,
    },
    Other,
}

#[derive(Debug, PartialEq)]
enum Escape {
    None,
    Begun,
    /// `\u`, with its digits so far.
    Unicode(String),
}

impl Input {
    fn new(counted: Option<&'static str>) -> Self {
        Self {
            counted,
            ..Self::default()
        }
    }

    /// Reads the next fragment, and gives each path it finished, by its key.
    fn push(&mut self, fragment: &str) -> Vec<(String, String)> {
        let mut paths = Vec::new();
        for char in fragment.chars() {
            let Some(text) = &mut self.string else {
                self.between(char);
                continue;
            };
            if char == '"' && text.escape == Escape::None {
                match self.string.take().map(|text| text.role) {
                    Some(Role::Key(raw)) => self.candidate = unescaped(&raw),
                    Some(Role::Path(raw)) => paths.push((self.key.clone(), unescaped(&raw))),
                    _ => {}
                }
                continue;
            }
            let newline = text.escape.read(char);
            match &mut text.role {
                Role::Key(raw) | Role::Path(raw) => raw.push(char),
                Role::Counted { line_begins } => {
                    if let Some(newline) = newline {
                        self.lines += u64::from(*line_begins);
                        *line_begins = newline;
                    }
                }
                Role::Other => {}
            }
        }
        paths
    }

    /// Reads a character outside any string.
    fn between(&mut self, char: char) {
        match char {
            '"' => {
                let role = if !std::mem::take(&mut self.after_colon) {
                    Role::Key(String::new())
                } else if self.counted == Some(self.key.as_str()) {
                    Role::Counted { line_begins: true }
                } else if tools::PATH_KEYS.contains(&self.key.as_str()) {
                    Role::Path(String::new())
                } else {
                    Role::Other
                };
                self.string = Some(Text {
                    role,
                    escape: Escape::None,
                });
            }
            ':' => {
                self.key = std::mem::take(&mut self.candidate);
                self.after_colon = true;
            }
            _ if char.is_whitespace() => {}
            _ => self.after_colon = false,
        }
    }
}

impl Escape {
    /// Reads the next character of a string: whether the one it stands for
    /// is a newline, once it is whole.
    fn read(&mut self, char: char) -> Option<bool> {
        match self {
            Self::None if char == '\\' => {
                *self = Self::Begun;
                None
            }
            Self::None => Some(false),
            Self::Begun if char == 'u' => {
                *self = Self::Unicode(String::new());
                None
            }
            Self::Begun => {
                *self = Self::None;
                Some(char == 'n')
            }
            Self::Unicode(digits) => {
                digits.push(char);
                if digits.len() < 4 {
                    return None;
                }
                let newline = digits.eq_ignore_ascii_case("000a");
                *self = Self::None;
                Some(newline)
            }
        }
    }
}

/// The text a JSON string stands for.
fn unescaped(raw: &str) -> String {
    serde_json::from_str(&format!("\"{raw}\"")).unwrap_or_default()
}
