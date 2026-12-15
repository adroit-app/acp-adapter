//! Pi as an ACP agent, through its RPC mode (`pi --mode rpc`).
//!
//! [`adapter`] gives the ACP Agent for a [`PiConfig`]; connect it to a
//! client over stdio or in-process. Each session runs its own Pi, and the
//! session's id is Pi's, so `pi --session <id>` opens the same
//! conversation. Pi asks no permissions of its own; acp-adapter loads an
//! extension into it that asks before a command runs or a file changes.

pub mod process;
pub mod sessions;
pub mod tools;
pub mod translate;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::acp::BoxFuture;
use crate::acp::v1::schema::SessionId;
use crate::adapter::{
    Adapter, AgentInfo, AgentLink, Backend, HistoryEntry, ListQuery, Open, Opened, SessionPage,
};
use crate::links::{self, Images};
use tokio::sync::mpsc;

/// How Pi is given the image a prompt links to: its bytes, up to what the
/// strictest model API Pi may send them to takes.
const IMAGES: Images = Images::Data {
    max: links::ANTHROPIC_IMAGE_MAX,
};

/// The permission gate's source, loaded into Pi as an extension.
const GATE: &str = include_str!("pi/gate.ts");

/// How Pi is run.
#[derive(Clone, Debug)]
pub struct PiConfig {
    /// The `pi` program, looked up on `PATH` when not a path.
    pub program: PathBuf,
    /// The model Pi starts with, as Pi's `--model` takes it; its settings
    /// decide without one.
    pub model: Option<String>,
    /// The thinking level Pi starts with, as Pi's `--thinking` takes it.
    pub thinking: Option<String>,
    /// Where Pi keeps its sessions, given to Pi as `--session-dir`; Pi's
    /// own default without one.
    pub session_dir: Option<PathBuf>,
    /// More arguments for Pi, after acp-adapter's own.
    pub args: Vec<OsString>,
    /// The environment every `pi` the adapter starts runs with, over the
    /// inherited one; where it says Pi keeps its sessions, they are listed
    /// and loaded from.
    pub env: crate::command::Env,
}

impl Default for PiConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl PiConfig {
    /// Runs `pi` from `PATH`.
    pub fn new() -> Self {
        Self {
            program: PathBuf::from("pi"),
            model: None,
            thinking: None,
            session_dir: None,
            args: Vec::new(),
            env: Vec::new(),
        }
    }
}

/// Which of Pi's sessions a Pi process opens.
#[derive(Clone, Debug, PartialEq)]
pub enum Opening {
    /// A new session with this id.
    New(String),
    /// The session in this file.
    File(PathBuf),
    /// A copy of the session in `file`, a new session with the id `id`.
    Fork { file: PathBuf, id: String },
}

/// The arguments Pi is started with for a session, the permission gate at
/// `gate` loaded and the session's instructions in the file `instructions`
/// appended to its system prompt.
pub fn arguments(
    config: &PiConfig,
    gate: &Path,
    opening: &Opening,
    instructions: Option<&Path>,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["--mode".into(), "rpc".into(), "-e".into(), gate.into()];
    match opening {
        Opening::New(id) => args.extend(["--session-id".into(), id.into()]),
        Opening::File(file) => args.extend(["--session".into(), file.into()]),
        Opening::Fork { file, id } => args.extend([
            "--fork".into(),
            file.into(),
            "--session-id".into(),
            id.into(),
        ]),
    }
    // Pi reads a value naming a file that exists as that file, and any other
    // as the text itself: the text is always passed as a file, so it is never
    // taken for a path.
    if let Some(instructions) = instructions {
        args.extend(["--append-system-prompt".into(), instructions.into()]);
    }
    if let Some(dir) = &config.session_dir {
        args.extend(["--session-dir".into(), dir.into()]);
    }
    if let Some(model) = &config.model {
        args.extend(["--model".into(), model.into()]);
    }
    if let Some(thinking) = &config.thinking {
        args.extend(["--thinking".into(), thinking.into()]);
    }
    args.extend(config.args.iter().cloned());
    args
}

/// Writes the permission gate, and the session's instructions when it has
/// any, where Pi can load them: a fresh directory only this user can enter,
/// kept by the session until its Pi ends. Not shared files in the temporary
/// directory: another user could plant or swap them before Pi loads them.
type Private = (tempfile::TempDir, PathBuf, Option<PathBuf>);

fn private(instructions: Option<&str>) -> Result<Private, crate::acp::Error> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("acp-adapter-pi-");
    // tempfile makes a directory 0o777 less the umask unless told otherwise.
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let dir = builder.tempdir().map_err(|error| {
        crate::acp::Error::internal_error().data(format!(
            "could not make a private directory for Pi's permission gate: {error}"
        ))
    })?;
    let path = dir.path().join("gate.ts");
    std::fs::write(&path, GATE).map_err(|error| {
        crate::acp::Error::internal_error().data(format!(
            "could not write Pi's permission gate to {}: {error}",
            path.display()
        ))
    })?;
    let instructions = instructions
        .map(|text| {
            let path = dir.path().join("instructions.md");
            std::fs::write(&path, text).map(|()| path).map_err(|error| {
                crate::acp::Error::internal_error().data(format!(
                    "could not write the session's instructions: {error}"
                ))
            })
        })
        .transpose()?;
    Ok((dir, path, instructions))
}

/// Pi behind the shared ACP agent.
pub struct PiBackend {
    config: PiConfig,
}

impl PiBackend {
    pub fn new(config: PiConfig) -> Self {
        Self { config }
    }
}

/// The ACP Agent for Pi run as `config` says.
pub fn adapter(config: PiConfig) -> Adapter<PiBackend> {
    Adapter::new(PiBackend::new(config))
}

impl Backend for PiBackend {
    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "acp-adapter".into(),
            title: Some("Pi (acp-adapter)".into()),
            version: env!("CARGO_PKG_VERSION").into(),
            load_session: true,
            image: true,
            embedded_context: true,
            auth_methods: Vec::new(),
            logout: false,
            list_sessions: true,
            set_title: false,
            fork_session: true,
            mcp_servers: false,
        }
    }

    fn instructions(&self) -> Option<crate::adapter::instructions::Placement> {
        Some(crate::adapter::instructions::Placement::SystemPrompt)
    }

    fn list_sessions(
        &self,
        query: ListQuery,
    ) -> BoxFuture<'static, Result<SessionPage, crate::acp::Error>> {
        let root = sessions::sessions_dir(self.config.session_dir.as_deref(), &self.config.env);
        Box::pin(async move {
            let Some(root) = root else {
                return Ok(SessionPage::default());
            };
            tokio::task::spawn_blocking(move || sessions::list(&root, &query))
                .await
                .map_err(|error| crate::acp::Error::internal_error().data(error.to_string()))?
        })
    }

    /// Runs on the blocking pool: it finds and reads a loaded session's file
    /// before Pi starts.
    fn open(&self, open: Open) -> BoxFuture<'static, Result<Opened, crate::acp::Error>> {
        let config = self.config.clone();
        let prepared = (|| -> Result<_, crate::acp::Error> {
            let gate = private(open.instructions.as_deref())?;
            if !open.load && open.fork.is_none() {
                return Ok((gate, Opening::New(open.session_id.0.to_string()), None));
            }
            // A fork reads the session it copies; the copy has no file yet.
            let id = open.fork.as_ref().unwrap_or(&open.session_id).0.to_string();
            let file = sessions::sessions_dir(config.session_dir.as_deref(), &config.env)
                .and_then(|root| sessions::find(&root, &id))
                .ok_or_else(|| {
                    crate::acp::Error::invalid_params().data(format!("Pi has no session {id}"))
                })?;
            let jsonl = std::fs::read_to_string(&file).map_err(|error| {
                crate::acp::Error::internal_error()
                    .data(format!("could not read {}: {error}", file.display()))
            })?;
            let history = sessions::read(&open.session_id, &open.cwd, &jsonl);
            let opening = match open.fork {
                Some(_) => Opening::Fork {
                    file,
                    id: open.session_id.0.to_string(),
                },
                None => Opening::File(file),
            };
            Ok((gate, opening, Some(history)))
        })();
        Box::pin(async move {
            let ((gate_dir, gate, instructions), opening, history) = prepared?;
            let launch = process::Launch {
                args: arguments(&config, &gate, &opening, instructions.as_deref()),
                program: config.program,
                cwd: open.cwd.clone(),
                env: config.env,
            };
            let pi = translate::Pi::new(open.session_id, open.cwd);
            let opened = process::open(&launch, pi).await?;
            let (commands, commanded) = mpsc::unbounded_channel();
            let (events, received) = mpsc::unbounded_channel();
            for event in opened.events {
                let _ = events.send(event);
            }
            tokio::spawn(async move {
                // Held until Pi stops, not just until it starts: Pi may read
                // its extensions and instructions again while it runs.
                let _gate_dir = gate_dir;
                process::drive(opened.server, opened.pi, commanded, events).await;
            });
            Ok(Opened {
                link: AgentLink {
                    commands: links::attaching(commands, IMAGES),
                    events: received,
                },
                history: history
                    .map(|history| {
                        history
                            .updates
                            .into_iter()
                            .map(HistoryEntry::from)
                            .collect()
                    })
                    .unwrap_or_default(),
                // Pi does not record the ids prompts were sent under.
                prompts: Vec::new(),
                session_id: Some(SessionId::new(opened.ready.id)),
                config_options: opened.ready.config_options,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_takes_no_context_as_its_sessions_would_replay_it_as_the_user_s() {
        assert!(!PiBackend::new(PiConfig::new()).takes_context());
    }

    fn strings(args: &[OsString]) -> Vec<&str> {
        args.iter().map(|arg| arg.to_str().unwrap()).collect()
    }

    #[test]
    fn a_new_session_runs_pi_in_rpc_mode_under_the_session_s_id_with_the_gate() {
        let args = arguments(
            &PiConfig::new(),
            Path::new("/tmp/gate.ts"),
            &Opening::New("s1".into()),
            None,
        );
        assert_eq!(
            strings(&args),
            ["--mode", "rpc", "-e", "/tmp/gate.ts", "--session-id", "s1"]
        );
    }

    #[test]
    fn a_loaded_session_opens_its_file_and_pi_s_own_arguments_come_last() {
        let config = PiConfig {
            model: Some("anthropic/claude-sonnet-4-5".into()),
            thinking: Some("high".into()),
            session_dir: Some("/sessions".into()),
            args: vec!["--no-skills".into()],
            ..PiConfig::new()
        };
        let args = arguments(
            &config,
            Path::new("/tmp/gate.ts"),
            &Opening::File("/sessions/1_s1.jsonl".into()),
            None,
        );
        assert_eq!(
            strings(&args),
            [
                "--mode",
                "rpc",
                "-e",
                "/tmp/gate.ts",
                "--session",
                "/sessions/1_s1.jsonl",
                "--session-dir",
                "/sessions",
                "--model",
                "anthropic/claude-sonnet-4-5",
                "--thinking",
                "high",
                "--no-skills",
            ]
        );
    }

    #[test]
    fn a_session_s_instructions_are_appended_to_pi_s_system_prompt_from_their_file() {
        let args = arguments(
            &PiConfig::new(),
            Path::new("/tmp/gate.ts"),
            &Opening::New("s1".into()),
            Some(Path::new("/tmp/instructions.md")),
        );
        assert_eq!(
            strings(&args)[6..],
            ["--append-system-prompt", "/tmp/instructions.md"]
        );
    }

    #[test]
    fn the_instructions_file_holds_the_text_as_given_beside_the_gate() {
        let (dir, gate, instructions) = private(Some("Keep your plan.\n")).unwrap();
        let instructions = instructions.expect("a file");
        assert_eq!(instructions.parent(), gate.parent());
        assert!(instructions.starts_with(dir.path()));
        assert_eq!(
            std::fs::read_to_string(instructions).unwrap(),
            "Keep your plan.\n"
        );
        let (_dir, _gate, none) = private(None).unwrap();
        assert_eq!(none, None);
    }

    #[test]
    fn a_fork_copies_the_session_s_file_into_a_new_session_under_the_fork_s_id() {
        let args = arguments(
            &PiConfig::new(),
            Path::new("/tmp/gate.ts"),
            &Opening::Fork {
                file: "/sessions/1_s1.jsonl".into(),
                id: "s2".into(),
            },
            None,
        );
        assert_eq!(
            strings(&args),
            [
                "--mode",
                "rpc",
                "-e",
                "/tmp/gate.ts",
                "--fork",
                "/sessions/1_s1.jsonl",
                "--session-id",
                "s2",
            ]
        );
    }

    #[test]
    fn each_gate_is_written_into_a_fresh_directory_of_its_own() {
        let (first_dir, first, _) = private(None).unwrap();
        let (second_dir, second, _) = private(None).unwrap();

        assert_eq!(std::fs::read_to_string(&first).unwrap(), GATE);
        assert_eq!(first.parent(), Some(first_dir.path()));
        assert_eq!(second.parent(), Some(second_dir.path()));
        assert_ne!(first_dir.path(), second_dir.path());
        assert_ne!(first_dir.path(), std::env::temp_dir());
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_running_the_adapter_can_enter_the_gate_s_directory() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let (dir, _, _) = private(None).unwrap();

        let metadata = std::fs::metadata(dir.path()).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
        // SAFETY: geteuid reads the process's own id and cannot fail.
        assert_eq!(metadata.uid(), unsafe { libc::geteuid() });
    }

    #[test]
    fn the_gate_s_directory_is_removed_once_its_pi_no_longer_needs_it() {
        let (dir, file, _) = private(None).unwrap();
        let path = dir.path().to_path_buf();

        drop(dir);

        assert!(!file.exists());
        assert!(!path.exists());
    }

    #[test]
    fn the_gate_asks_under_the_title_the_translation_answers() {
        assert!(GATE.contains(&format!("\"{}\"", translate::GATE_TITLE)));
    }
}

#[cfg(test)]
mod gate_tests {
    #[test]
    fn the_permission_gate_covers_each_command_tool_the_translator_recognizes() {
        let declaration = super::GATE
            .lines()
            .find(|line| line.contains("const GATED"))
            .unwrap();
        for tool in ["bash", "powershell", "write", "edit"] {
            assert!(
                declaration.contains(&format!("\"{tool}\"")),
                "{tool} bypasses the permission gate"
            );
        }
    }
}
