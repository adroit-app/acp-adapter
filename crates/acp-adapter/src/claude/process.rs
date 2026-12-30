//! Claude Code's process for one session: started when the session opens,
//! resumed by the session's id for the next prompt or change when it ended,
//! and fed what the translation says.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::acp::v1::schema::McpServer;
use crate::adapter::{AgentCommand, AgentEvent, AskId};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;

use crate::claude::permission::{self, Listener, Writer};
use crate::claude::translate::{Claude, PermissionCall, ToClaude};

/// How one session's Claude Code is started.
#[derive(Clone, Debug)]
pub struct Launch {
    pub program: PathBuf,
    pub cwd: PathBuf,
    pub session: String,
    /// Whether Claude Code already has a conversation under `session`, so the
    /// first start resumes it rather than starting it.
    pub resume: bool,
    /// The conversation a forked session copies: each start copies that
    /// conversation into `session` (`--fork-session`) until Claude Code has
    /// written the copy's transcript, and starts after that resume the copy.
    pub fork: Option<String>,
    pub model: Option<String>,
    pub permission_mode: Option<String>,
    /// The program and arguments that serve the permission prompt tool; the
    /// bridge's address is added last.
    pub permission_helper: Vec<OsString>,
    pub mcp_servers: Vec<McpServer>,
    pub args: Vec<OsString>,
    /// Claude Code's configuration directory, where the session's transcript
    /// is.
    pub config_dir: Option<PathBuf>,
    /// The environment Claude Code runs with, over the inherited one.
    pub env: crate::command::Env,
    /// Titles the user set before the session had a transcript, by session,
    /// written once a turn made one.
    pub pending_titles: PendingTitles,
    /// The session's standing instructions, appended to Claude Code's system
    /// prompt by every start.
    pub instructions: Option<String>,
}

/// Titles waiting for their session's transcript, by session id.
pub type PendingTitles = std::sync::Arc<std::sync::Mutex<HashMap<String, String>>>;

/// Claude Code's MCP configuration: the permission prompt tool, then the
/// servers the client gave the session.
pub fn mcp_config(helper: &[OsString], address: &str, servers: &[McpServer]) -> Value {
    let mut config = serde_json::Map::new();
    if let Some((program, args)) = helper.split_first() {
        let mut args: Vec<Value> = args
            .iter()
            .map(|arg| json!(arg.to_string_lossy()))
            .collect();
        args.push(json!(address));
        config.insert(
            permission::SERVER.into(),
            json!({ "type": "stdio", "command": program.to_string_lossy(), "args": args }),
        );
    }
    for server in servers {
        let Ok(server) = serde_json::to_value(server) else {
            continue;
        };
        let Some(name) = server["name"].as_str() else {
            continue;
        };
        let pairs = |list: &Value| -> Value {
            Value::Object(
                list.as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|pair| {
                        Some((pair["name"].as_str()?.to_string(), pair["value"].clone()))
                    })
                    .collect(),
            )
        };
        let entry = if let Some(command) = server["command"].as_str() {
            json!({ "type": "stdio", "command": command, "args": server["args"], "env": pairs(&server["env"]) })
        } else if let Some(url) = server["url"].as_str() {
            let kind = server["type"].as_str().unwrap_or("http");
            json!({ "type": kind, "url": url, "headers": pairs(&server["headers"]) })
        } else {
            continue;
        };
        config.insert(name.to_string(), entry);
    }
    json!({ "mcpServers": config })
}

/// The arguments Claude Code is started with.
pub fn arguments(launch: &Launch, config: &Path, resume: bool) -> Vec<OsString> {
    let mut args: Vec<OsString> = launch.args.clone();
    args.extend(
        [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--replay-user-messages",
            "--permission-prompt-tool",
            permission::TOOL,
            "--mcp-config",
        ]
        .map(OsString::from),
    );
    args.push(config.as_os_str().to_owned());
    if let Some(instructions) = &launch.instructions {
        args.push("--append-system-prompt".into());
        args.push(instructions.into());
    }
    if let Some(model) = &launch.model {
        args.push("--model".into());
        args.push(model.into());
    }
    if let Some(mode) = &launch.permission_mode {
        args.push("--permission-mode".into());
        args.push(mode.into());
    }
    match (&launch.fork, resume) {
        (Some(original), false) => {
            args.push("--resume".into());
            args.push(original.into());
            args.push("--fork-session".into());
            args.push("--session-id".into());
        }
        (_, true) => args.push("--resume".into()),
        (None, false) => args.push("--session-id".into()),
    }
    args.push(launch.session.clone().into());
    args
}

struct Running {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    /// Whether this process took a prompt.
    took: bool,
    /// Whether a prompt was written to this process, so that its
    /// conversation may exist.
    prompted: bool,
}

impl Running {
    /// Writes one message as a line.
    async fn write(&mut self, message: &Value) {
        let mut line = message.to_string();
        line.push('\n');
        if self.stdin.write_all(line.as_bytes()).await.is_err() || self.stdin.flush().await.is_err()
        {
            tracing::warn!("Claude Code stopped reading");
        }
    }

    fn start(launch: &Launch, config: &Path, resume: bool) -> std::io::Result<Self> {
        let mut command = Command::new(&launch.program);
        crate::command::set(&mut command, &launch.env);
        #[cfg(feature = "v2")]
        command.env("CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS", "1");
        let mut child = command
            .args(arguments(launch, config, resume))
            .current_dir(&launch.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "acp_adapter::claude", "{line}");
                }
            });
        }
        Ok(Self {
            stdin: child.stdin.take().expect("piped"),
            lines: BufReader::new(child.stdout.take().expect("piped")).lines(),
            child,
            took: false,
            prompted: false,
        })
    }
}

/// What a session's Claude Code runs with: a private directory, the bridge
/// its permission prompts reach, and the MCP configuration naming both.
fn prepare(launch: &Launch) -> Result<(tempfile::TempDir, Listener, PathBuf), String> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("acp-adapter-");
    // tempfile makes a directory 0o777 less the umask unless told otherwise.
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let private = builder
        .tempdir()
        .map_err(|error| format!("could not make a private directory: {error}"))?;
    let listener = Listener::bind(private.path())
        .map_err(|error| format!("could not listen for permission prompts: {error}"))?;
    let config = private.path().join("mcp.json");
    let mcp = mcp_config(
        &launch.permission_helper,
        listener.address(),
        &launch.mcp_servers,
    );
    std::fs::write(&config, mcp.to_string())
        .map_err(|error| format!("could not write the MCP configuration: {error}"))?;
    Ok((private, listener, config))
}

/// Serves a session whose Claude Code cannot run: each prompt fails with
/// `error`, so none waits for a turn that never comes.
async fn unable(
    error: String,
    mut commands: mpsc::UnboundedReceiver<AgentCommand>,
    events: mpsc::UnboundedSender<AgentEvent>,
) {
    while let Some(command) = commands.recv().await {
        match command {
            AgentCommand::Prompt { .. } => {
                let _ = events.send(AgentEvent::TurnFailed {
                    error: error.clone(),
                });
            }
            AgentCommand::Withdraw { ids } => {
                for id in ids {
                    let _ = events.send(AgentEvent::Recalled { id, recalled: true });
                }
            }
            AgentCommand::ReadContext { read } => {
                let _ = events.send(AgentEvent::ContextRead {
                    read,
                    result: Err(error.clone()),
                });
            }
            AgentCommand::Mcp { read, .. } => {
                let _ = events.send(AgentEvent::McpAnswered {
                    read,
                    result: Err(error.clone()),
                });
            }
            _ => {}
        }
    }
}

/// Drives one session's Claude Code until `commands` closes.
pub async fn drive(
    launch: Launch,
    mut claude: Claude,
    mut commands: mpsc::UnboundedReceiver<AgentCommand>,
    events: mpsc::UnboundedSender<AgentEvent>,
) {
    // The private directory lives as long as the session drives.
    let (_private, listener, config) = match prepare(&launch) {
        Ok(prepared) => prepared,
        Err(error) => {
            tracing::error!(%error, "could not prepare Claude Code's session");
            return unable(error, commands, events).await;
        }
    };
    let mut resume = launch.resume;
    let mut running: Option<Running> = None;
    let mut waiting: HashMap<AskId, Writer> = HashMap::new();
    let mut asked = 0u64;
    // The title last read from the transcript.
    let mut title: Option<String> = None;
    let (calls, mut called) = mpsc::unbounded_channel::<(Value, Writer)>();
    // Claude Code runs from the moment the session opens, so that it says
    // its model before the first prompt. One that cannot start is tried
    // again for the first prompt, which fails if it still cannot.
    start(&launch, &config, &mut resume, &mut running, &mut claude).await;
    loop {
        let told = tokio::select! {
            command = commands.recv() => match command {
                Some(command) => {
                    for out in claude.command(command) {
                        if let ToClaude::Recalled { id, recalled } = out {
                            let _ = events.send(AgentEvent::Recalled { id, recalled });
                            continue;
                        }
                        if let ToClaude::Told(event) = out {
                            let _ = events.send(*event);
                            continue;
                        }
                        let failed = carry_out(out, &launch, &config, &mut resume, &mut running, &mut waiting, &mut claude).await;
                        if failed {
                            // Nothing was written; the prompt fails, or the
                            // change is refused, as it is.
                            for event in claude.unstarted(could_not_start(&launch)) {
                                let _ = events.send(event);
                            }
                        }
                    }
                    Vec::new()
                }
                None => break,
            },
            line = async {
                match running.as_mut() {
                    Some(running) => running.lines.next_line().await,
                    None => std::future::pending().await,
                }
            } => match line {
                Ok(Some(line)) => match serde_json::from_str::<Value>(&line) {
                    Ok(message) => {
                        #[cfg(feature = "v2")]
                        if let Some(file) = claude.output_file(&message) {
                            claude.read_output(output_end(&file, OUTPUT_SHOWN).await);
                        }
                        let events = claude.message(&message);
                        if let Some(running) = running.as_mut() {
                            running.took |= events.iter().any(|event| matches!(event, AgentEvent::Taken { .. }));
                            for message in claude.to_write() {
                                running.write(&message).await;
                            }
                        }
                        events
                    }
                    Err(_) => Vec::new(),
                },
                _ => {
                    let (mut took, mut prompted) = (false, false);
                    if let Some(mut ended) = running.take() {
                        let _ = ended.child.wait().await;
                        took = ended.took;
                        prompted = ended.prompted;
                    }
                    // The conversation exists once a prompt was written; the
                    // next start resumes it. A fork's copy is looked for
                    // before each start instead.
                    resume |= prompted && launch.fork.is_none();
                    waiting.clear();
                    // A reading asked as Claude Code ended on its own goes to
                    // a new one. One that never took a prompt is not started
                    // again for it, so that a Claude Code that cannot start
                    // fails the reading.
                    let unread = if took { claude.take_unread() } else { Vec::new() };
                    let mut told = claude.ended();
                    if took && claude.between_turns_untaken() {
                        // It ended between turns, with a prompt it never
                        // read: a new one reads it. One that never took a
                        // prompt is not started again, so a Claude Code that
                        // cannot start fails the turn.
                        let mut failed = false;
                        let mut given_back = Vec::new();
                        for out in claude.restarted() {
                            if let ToClaude::Recalled { id, recalled } = out {
                                given_back.push(AgentEvent::Recalled { id, recalled });
                                continue;
                            }
                            failed |= carry_out(out, &launch, &config, &mut resume, &mut running, &mut waiting, &mut claude).await;
                        }
                        // One that could not be started ends the turn, and
                        // the session takes what it asked back as given back.
                        if failed {
                            told.extend(claude.exited());
                        } else {
                            told.extend(given_back);
                        }
                    } else {
                        told.extend(claude.exited());
                    }
                    for command in unread {
                        for out in claude.command(command) {
                            if carry_out(out, &launch, &config, &mut resume, &mut running, &mut waiting, &mut claude).await {
                                told.extend(claude.unstarted(could_not_start(&launch)));
                            }
                        }
                    }
                    told
                }
            },
            accepted = listener.accept() => {
                if let Ok((read, write)) = accepted {
                    let calls = calls.clone();
                    tokio::spawn(async move {
                        if let Ok(call) = permission::read_call(read).await {
                            let _ = calls.send((call, write));
                        }
                    });
                }
                Vec::new()
            },
            Some((call, write)) = called.recv() => {
                asked += 1;
                let ask = AskId(format!("ask-{asked}"));
                waiting.insert(ask.clone(), write);
                claude.asked(ask, PermissionCall::from_arguments(&call))
            },
        };
        let turn_ended = told.iter().any(|event| {
            matches!(
                event,
                AgentEvent::TurnEnded { .. }
                    | AgentEvent::TurnFailed { .. }
                    | AgentEvent::SignInRequired { .. }
            )
        });
        for event in told {
            let _ = events.send(event);
        }
        if turn_ended && let Some(titled) = titles_after_turn(&launch, &mut title).await {
            let _ = events.send(titled);
        }
    }
    if let Some(mut running) = running {
        let _ = running.child.start_kill();
        let _ = running.child.wait().await;
    }
}

fn could_not_start(launch: &Launch) -> String {
    format!("could not start {}", launch.program.display())
}

/// After a turn: writes a title the user set before the transcript existed,
/// and tells the title the transcript holds when it is new. The transcript
/// exists once a turn ran.
async fn titles_after_turn(launch: &Launch, told: &mut Option<String>) -> Option<AgentEvent> {
    let (dir, cwd, session) = (
        launch.config_dir.clone()?,
        launch.cwd.clone(),
        launch.session.clone(),
    );
    // The search reads directories, so it runs on the blocking pool.
    let path =
        tokio::task::spawn_blocking(move || crate::claude::transcript::find(&dir, &cwd, &session))
            .await
            .ok()??;
    let pending = launch
        .pending_titles
        .lock()
        .ok()
        .and_then(|mut pending| pending.remove(&launch.session));
    if let Some(title) = pending
        && let Err(error) = append_title(&path, &launch.session, &title).await
    {
        tracing::warn!(%error, "could not record the session's title");
    }
    let jsonl = tokio::fs::read_to_string(&path).await.ok()?;
    let (title, by_user) = crate::claude::transcript::title(&jsonl)?;
    if told.as_deref() == Some(title.as_str()) {
        return None;
    }
    *told = Some(title.clone());
    Some(AgentEvent::Titled { title, by_user })
}

/// Appends a title the user set to the transcript at `path`, as Claude Code
/// records a rename.
pub async fn append_title(path: &Path, session: &str, title: &str) -> std::io::Result<()> {
    let mut file = tokio::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .await?;
    let mut line = crate::claude::transcript::title_entry(session, title);
    line.push('\n');
    file.write_all(line.as_bytes()).await?;
    file.flush().await
}

/// Whether Claude Code has written a forked session's copy. Not assumed
/// from a start or a turn: a start that ended before Claude Code wrote it
/// would leave nothing to resume, so until it is there each start copies the
/// conversation again.
async fn copied(launch: &Launch) -> bool {
    let Some(dir) = launch.config_dir.clone() else {
        return false;
    };
    let (cwd, session) = (launch.cwd.clone(), launch.session.clone());
    // The search reads directories, so it runs on the blocking pool.
    tokio::task::spawn_blocking(move || crate::claude::transcript::find(&dir, &cwd, &session))
        .await
        .ok()
        .flatten()
        .is_some()
}

/// Starts Claude Code with the model and permission mode the translation
/// holds, and writes what the translation asks of each new start. True when
/// it could not be started.
async fn start(
    launch: &Launch,
    config: &Path,
    resume: &mut bool,
    running: &mut Option<Running>,
    claude: &mut Claude,
) -> bool {
    if !*resume && launch.fork.is_some() {
        *resume = copied(launch).await;
    }
    let mut launch = Launch {
        model: claude.model(),
        permission_mode: claude.permission_mode(),
        ..launch.clone()
    };
    if let Some(effort) = claude.effort() {
        launch.args.extend(["--effort".into(), effort.into()]);
    }
    match Running::start(&launch, config, *resume) {
        Ok(mut started) => {
            for message in claude.started() {
                started.write(&message).await;
            }
            *running = Some(started);
            false
        }
        Err(error) => {
            tracing::error!(%error, "could not start Claude Code");
            true
        }
    }
}

/// Carries out one thing the translation said. True when Claude Code could
/// not be started for it.
async fn carry_out(
    out: ToClaude,
    launch: &Launch,
    config: &Path,
    resume: &mut bool,
    running: &mut Option<Running>,
    waiting: &mut HashMap<AskId, Writer>,
    claude: &mut Claude,
) -> bool {
    match out {
        ToClaude::Write(message) => {
            if running.is_none() && start(launch, config, resume, running, claude).await {
                return true;
            }
            if let Some(process) = running.as_mut() {
                process.prompted |= message["type"] == "user";
                process.write(&message).await;
            }
        }
        ToClaude::Interrupt(message) => {
            if let Some(process) = running.as_mut() {
                process.write(&message).await;
            }
        }
        ToClaude::Reply { ask, reply } => {
            if let Some(write) = waiting.remove(&ask) {
                let _ = permission::write_reply(write, &reply).await;
            }
        }
        // Nothing is asked of Claude Code: `drive` tells the session.
        ToClaude::Recalled { .. } | ToClaude::Told(_) => {}
    }
    false
}

/// How long `claude auth …` may take before its answer is given up on.
const AUTH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long Claude Code may take to say its version.
const VERSION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Asks `program auth status --json` whether Claude Code is signed in. A
/// program that cannot be run, or that does not answer in time, leaves it
/// unknown.
pub async fn sign_in(program: &Path, env: &[(OsString, OsString)]) -> crate::claude::auth::SignIn {
    sign_in_with_args(program, &[], env).await
}

pub(super) async fn sign_in_with_args(
    program: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
) -> crate::claude::auth::SignIn {
    let mut command = Command::new(program);
    crate::command::set(&mut command, env);
    let output = command
        .args(args)
        .args(["auth", "status", "--json"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(AUTH_TIMEOUT, output).await {
        Ok(Ok(output)) => crate::claude::auth::sign_in(&String::from_utf8_lossy(&output.stdout)),
        _ => crate::claude::auth::SignIn::Unknown,
    }
}

/// Whether `program`, run with `args` and `env` in `cwd` as the session runs
/// it, takes `--system-prompt-snapshot`, as its `--version` tells. One that
/// does not say is taken not to: without the option it at least starts.
pub(super) async fn takes_snapshot(
    program: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    cwd: &Path,
) -> bool {
    version(program, args, env, cwd)
        .await
        .is_some_and(|output| crate::claude::version::takes_snapshot(&output))
}

/// Whether `program`, run with `args` and `env`, resumes a conversation in
/// another folder than its own, as its `--version` tells.
pub(super) async fn resumes_elsewhere(
    program: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
) -> bool {
    version(program, args, env, Path::new("."))
        .await
        .is_some_and(|output| crate::claude::version::resumes_elsewhere(&output))
}

/// What `program --version`, run with `args` and `env` in `cwd`, prints.
async fn version(
    program: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    cwd: &Path,
) -> Option<String> {
    let mut command = Command::new(program);
    crate::command::set(&mut command, env);
    let output = command
        .args(args)
        .arg("--version")
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(VERSION_TIMEOUT, output).await {
        Ok(Ok(output)) => Some(String::from_utf8_lossy(&output.stdout).into_owned()),
        _ => None,
    }
}

/// Signs Claude Code out with `program auth logout`.
pub async fn logout(program: &Path, env: &[(OsString, OsString)]) -> Result<(), crate::acp::Error> {
    let mut command = Command::new(program);
    crate::command::set(&mut command, env);
    let status = command
        .args(["auth", "logout"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status();
    match tokio::time::timeout(AUTH_TIMEOUT, status).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(crate::acp::Error::internal_error()
            .data(format!("`claude auth logout` failed: {status}"))),
        Ok(Err(error)) => Err(crate::acp::Error::internal_error().data(error.to_string())),
        Err(_) => Err(crate::acp::Error::internal_error()
            .data("`claude auth logout` did not finish".to_string())),
    }
}

/// The arguments that make Claude Code answer control requests and keep no
/// session of its own.
pub const USAGE_ARGS: &[&str] = &[
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--no-session-persistence",
];

/// Asks `program`, run with `env` and signed in with the configuration
/// directory `home` (over the one `env` names; its own choice without
/// either), how much of the account's usage limits is used, in a process
/// started for the question alone. No turn runs.
pub async fn read_usage(
    program: &Path,
    home: Option<&Path>,
    env: &[(OsString, OsString)],
    timeout: std::time::Duration,
) -> Result<crate::usage::AccountUsage, crate::usage::UsageError> {
    use crate::claude::transcript::CONFIG_DIR_VAR;
    use crate::usage::{AccountUsage, UsageError};
    let env = crate::command::with_dir(env, CONFIG_DIR_VAR, home);
    let home = crate::command::var(&env, CONFIG_DIR_VAR).map(PathBuf::from);
    let home = home.as_deref();
    let command = |args: &[&str]| {
        let mut command = Command::new(program);
        crate::command::set(&mut command, &env);
        command
            .args(args)
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command
    };
    let failed = |error: String| UsageError::Failed(error);
    let asked = async {
        let status = command(&["auth", "status", "--json"])
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|error| failed(format!("could not run {}: {error}", program.display())))?;
        if crate::claude::auth::sign_in(&String::from_utf8_lossy(&status.stdout))
            == crate::claude::auth::SignIn::SignedOut
        {
            return Err(failed("Claude Code is not signed in".into()));
        }
        let mut child = command(USAGE_ARGS)
            .spawn()
            .map_err(|error| failed(format!("could not run {}: {error}", program.display())))?;
        let mut stdin = child.stdin.take().expect("piped");
        let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
        let mut line = crate::claude::usage::request().to_string();
        line.push('\n');
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|error| failed(format!("Claude Code stopped reading: {error}")))?;
        stdin.flush().await.ok();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match crate::claude::usage::answer(&message) {
                Some(Ok(limits)) => {
                    return Ok(AccountUsage {
                        agent: "claude".into(),
                        account: crate::claude::usage::account(home),
                        limits,
                    });
                }
                Some(Err(error)) => return Err(failed(error)),
                None => {}
            }
        }
        Err(failed("Claude Code ended without telling its usage".into()))
    };
    tokio::time::timeout(timeout, asked)
        .await
        .unwrap_or_else(|_| Err(failed("Claude Code did not tell its usage in time".into())))
}

/// Resolve native startup settings in a disposable runtime, without a turn.
#[cfg(feature = "session-options")]
pub(super) async fn read_options(
    config: &crate::claude::ClaudeConfig,
    cwd: PathBuf,
    additional: Vec<PathBuf>,
    resume: Option<crate::acp::v1::schema::SessionId>,
) -> Result<Vec<crate::acp::v1::schema::SessionConfigOption>, crate::acp::Error> {
    let directory = crate::command::options_directory(&cwd).await?;
    let mut arguments = Vec::new();
    let mut extra = config.args.iter().peekable();
    while let Some(argument) = extra.next() {
        let text = argument.to_string_lossy();
        if text == "--" {
            return Err(crate::acp::Error::invalid_params()
                .data("options cannot be read with positional agent arguments"));
        }
        if text == "--mcp-config" {
            while extra
                .peek()
                .is_some_and(|next| !next.to_string_lossy().starts_with('-'))
            {
                extra.next();
            }
        } else if text == "--permission-prompt-tool" {
            extra.next();
        } else if !text.starts_with("--mcp-config=")
            && !text.starts_with("--permission-prompt-tool=")
        {
            arguments.push(argument.clone());
        }
    }
    let mut command = Command::new(&config.program);
    crate::command::set(&mut command, &config.process_env());
    command.args(arguments).args(USAGE_ARGS).args([
        "--strict-mcp-config",
        "--mcp-config",
        r#"{"mcpServers":{}}"#,
    ]);
    if let Some(model) = &config.model {
        command.args(["--model", model]);
    }
    if let Some(mode) = &config.permission_mode {
        command.args(["--permission-mode", mode]);
    }
    for path in additional {
        command.arg("--add-dir").arg(path);
    }
    if let Some(resume) = &resume {
        command.arg("--resume").arg(resume.0.as_ref());
    }
    let mut child = command
        .current_dir(directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            crate::acp::Error::internal_error()
                .data(format!("could not read Claude Code options: {error}"))
        })?;
    let mut input = child.stdin.take().expect("piped");
    let mut output = BufReader::new(child.stdout.take().expect("piped")).lines();
    let mut claude = crate::claude::translate::Claude::new(
        crate::acp::v1::schema::SessionId::new("options"),
        cwd,
    );
    claude.configure(config.model.clone(), config.permission_mode.clone());
    let asked = async {
        for request in claude.started() {
            let mut line = serde_json::to_vec(&request)
                .map_err(|error| crate::acp::Error::internal_error().data(error.to_string()))?;
            line.push(b'\n');
            input
                .write_all(&line)
                .await
                .map_err(|error| crate::acp::Error::internal_error().data(error.to_string()))?;
        }
        input
            .flush()
            .await
            .map_err(|error| crate::acp::Error::internal_error().data(error.to_string()))?;
        while let Some(line) = output
            .next_line()
            .await
            .map_err(|error| crate::acp::Error::internal_error().data(error.to_string()))?
        {
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message["type"] == "control_response" && message["response"]["subtype"] != "success"
            {
                return Err(crate::acp::Error::internal_error().data(
                    message["response"]["error"]
                        .as_str()
                        .unwrap_or("Claude Code refused to report its options")
                        .to_string(),
                ));
            }
            let events = claude.message(&message);
            if events
                .iter()
                .any(|event| matches!(event, AgentEvent::ConfigurationReady { ready: true }))
            {
                return Ok(claude.config_options());
            }
            if events
                .iter()
                .any(|event| matches!(event, AgentEvent::Asked { .. }))
            {
                return Err(crate::acp::Error::internal_error()
                    .data("Claude Code requested an action while its options were read"));
            }
        }
        Err(crate::acp::Error::internal_error()
            .data("Claude Code ended without reporting its options"))
    };
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), asked)
        .await
        .unwrap_or_else(|_| {
            Err(crate::acp::Error::internal_error()
                .data("Claude Code did not report its options in time"))
        });
    let _ = child.kill().await;
    let _ = child.wait().await;
    result
}

/// The most of a background shell's output its terminal shows: its end.
#[cfg(feature = "v2")]
const OUTPUT_SHOWN: u64 = 64 * 1024;

/// The last `limit` bytes of the file `file`; none when it cannot be read.
#[cfg(feature = "v2")]
async fn output_end(file: &Path, limit: u64) -> Vec<u8> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let read = async {
        let mut file = tokio::fs::File::open(file).await?;
        let length = file.metadata().await?.len();
        file.seek(std::io::SeekFrom::Start(length.saturating_sub(limit)))
            .await?;
        let mut output = Vec::new();
        file.take(limit).read_to_end(&mut output).await?;
        std::io::Result::Ok(output)
    };
    read.await.unwrap_or_else(|error| {
        tracing::debug!(%error, file = %file.display(), "could not read a background shell's output");
        Vec::new()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::v1::schema::McpServerStdio;
    use pretty_assertions::assert_eq;

    #[cfg(feature = "v2")]
    #[tokio::test]
    async fn a_finished_background_shell_s_output_is_read_from_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("bt1.output");
        std::fs::write(&file, b"0123456789").unwrap();
        assert_eq!(output_end(&file, 4).await, b"6789");
        assert_eq!(output_end(&file, 64).await, b"0123456789");
        assert_eq!(
            output_end(&dir.path().join("gone.output"), 4).await,
            b"",
            "a file gone shows no output"
        );
    }

    fn launch() -> Launch {
        Launch {
            program: "claude".into(),
            cwd: "/work".into(),
            session: "s1".into(),
            resume: false,
            fork: None,
            model: Some("opus".into()),
            permission_mode: None,
            permission_helper: vec!["/bin/acp-adapter".into(), "__permission-mcp".into()],
            mcp_servers: Vec::new(),
            args: Vec::new(),
            config_dir: None,
            env: Vec::new(),
            pending_titles: PendingTitles::default(),
            instructions: None,
        }
    }

    #[tokio::test]
    async fn a_session_claude_code_cannot_be_prepared_for_fails_each_prompt() {
        let (commands, commanded) = mpsc::unbounded_channel();
        let (events, mut told) = mpsc::unbounded_channel();
        tokio::spawn(unable("could not listen".into(), commanded, events));
        for id in ["p1", "p2"] {
            commands
                .send(AgentCommand::Prompt {
                    id: crate::adapter::PromptId(id.into()),
                    prompt: Vec::new(),
                    context: Vec::new(),
                })
                .unwrap();
            assert_eq!(
                told.recv().await,
                Some(AgentEvent::TurnFailed {
                    error: "could not listen".into()
                })
            );
        }
        drop(commands);
        assert_eq!(told.recv().await, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn only_the_user_running_the_adapter_can_enter_a_session_s_private_directory() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let (private, _listener, config) = prepare(&launch()).unwrap();

        let metadata = std::fs::metadata(private.path()).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
        // SAFETY: geteuid reads the process's own id and cannot fail.
        assert_eq!(metadata.uid(), unsafe { libc::geteuid() });
        assert_eq!(config.parent(), Some(private.path()));
    }

    #[test]
    fn claude_code_runs_in_print_mode_with_stream_json_and_the_permission_tool() {
        let args: Vec<String> = arguments(&launch(), Path::new("/tmp/mcp.json"), false)
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--replay-user-messages",
                "--permission-prompt-tool",
                "mcp__acp-adapter-permission__approve",
                "--mcp-config",
                "/tmp/mcp.json",
                "--model",
                "opus",
                "--session-id",
                "s1",
            ]
        );
    }

    #[test]
    fn a_session_claude_code_already_has_is_resumed() {
        let args = arguments(&launch(), Path::new("/tmp/mcp.json"), true);
        let tail: Vec<_> = args[args.len() - 2..].to_vec();
        assert_eq!(tail, [OsString::from("--resume"), OsString::from("s1")]);
    }

    #[test]
    fn a_fork_first_starts_as_a_copy_of_the_conversation_under_its_own_id() {
        let launch = Launch {
            fork: Some("original".into()),
            ..launch()
        };
        let args = arguments(&launch, Path::new("/tmp/mcp.json"), false);
        let tail: Vec<_> = args[args.len() - 5..].to_vec();
        assert_eq!(
            tail,
            [
                "--resume",
                "original",
                "--fork-session",
                "--session-id",
                "s1"
            ]
            .map(OsString::from)
        );
    }

    #[test]
    fn a_session_s_instructions_are_appended_to_the_system_prompt_on_every_start() {
        let instructed = Launch {
            instructions: Some("-Keep your plan on the timeline.".into()),
            ..launch()
        };
        for resume in [false, true] {
            let args = arguments(&instructed, Path::new("/tmp/mcp.json"), resume);
            let at = args
                .iter()
                .position(|arg| arg == "--append-system-prompt")
                .expect("the flag");
            assert_eq!(args[at + 1], "-Keep your plan on the timeline.");
        }
        let args = arguments(&launch(), Path::new("/tmp/mcp.json"), false);
        assert!(!args.iter().any(|arg| arg == "--append-system-prompt"));
    }

    #[test]
    fn a_fork_started_once_resumes_its_own_copy() {
        let launch = Launch {
            fork: Some("original".into()),
            ..launch()
        };
        let args = arguments(&launch, Path::new("/tmp/mcp.json"), true);
        let tail: Vec<_> = args[args.len() - 3..].to_vec();
        assert_eq!(tail, ["opus", "--resume", "s1"].map(OsString::from));
    }

    #[test]
    fn the_mcp_configuration_names_the_permission_server_and_the_client_s_servers() {
        let server = McpServer::Stdio(
            McpServerStdio::new("files", "/bin/files")
                .args(vec!["--root".to_string(), "/".to_string()]),
        );
        let config = mcp_config(&launch().permission_helper, "/tmp/p.sock", &[server]);
        assert_eq!(
            config["mcpServers"][permission::SERVER],
            json!({ "type": "stdio", "command": "/bin/acp-adapter", "args": ["__permission-mcp", "/tmp/p.sock"] })
        );
        assert_eq!(config["mcpServers"]["files"]["command"], "/bin/files");
        assert_eq!(
            config["mcpServers"]["files"]["args"],
            json!(["--root", "/"])
        );
    }
}
