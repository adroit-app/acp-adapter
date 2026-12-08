//! `acp-adapter`: coding agents speaking the Agent Client Protocol on stdio.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use acp_adapter::acp::{Client, ConnectTo, Stdio};
use acp_adapter::claude::{self, ClaudeConfig};
use acp_adapter::codex::{self, CodexConfig};
use acp_adapter::command::LoginCommand;
use acp_adapter::gemini::{self, GeminiConfig};
use acp_adapter::goose::{self, GooseConfig};
use acp_adapter::opencode::OpenCodeConfig;
use acp_adapter::pi::{self, PiConfig};
use clap::{Parser, Subcommand};

/// The hidden subcommand Claude Code starts as its permission prompt tool.
const PERMISSION_TOOL: &str = "__permission-mcp";

#[derive(Debug, Parser)]
#[command(
    name = "acp-adapter",
    version,
    about = "Make coding agents speak the Agent Client Protocol, with the same capabilities whatever the agent",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    /// Pass an agent that already speaks ACP through: `--wrap -- <command>…`.
    #[arg(long, requires = "command")]
    wrap: bool,
    /// The command of the agent `--wrap` runs.
    #[arg(last = true, requires = "wrap")]
    command: Vec<String>,
    #[command(subcommand)]
    agent: Option<Agent>,
}

#[derive(Debug, Subcommand)]
enum Agent {
    /// Antigravity CLI, through its official ACP server (`agy acp`).
    Antigravity {
        /// The `agy` program.
        #[arg(long, default_value = acp_adapter::antigravity::PROGRAM)]
        agy: PathBuf,
        /// Sign in through `agy acp --login` in this terminal and exit.
        #[arg(long)]
        login: bool,
        /// An environment variable the agent runs with; repeat for more.
        #[arg(long = "env", value_name = "NAME=VALUE", value_parser = env_pair)]
        env: Vec<(OsString, OsString)>,
        /// More arguments for Antigravity CLI, after `acp`.
        #[arg(last = true)]
        args: Vec<OsString>,
    },
    /// Claude Code, driven through its print mode.
    Claude {
        /// The model Claude Code uses.
        #[arg(long)]
        model: Option<String>,
        /// A Claude Code session the first new ACP session continues.
        #[arg(long)]
        resume: Option<String>,
        /// Claude Code's permission mode; its settings decide without one.
        #[arg(long)]
        permission_mode: Option<String>,
        /// The `claude` program.
        #[arg(long, default_value = "claude")]
        claude: PathBuf,
        /// Sign Claude Code in (`claude auth login`) in this terminal and
        /// exit, instead of serving ACP. ACP clients run this for the
        /// adapter's terminal login methods.
        #[arg(long)]
        login: bool,
        /// With `--login`, sign in with an Anthropic Console account rather
        /// than a Claude subscription.
        #[arg(long, requires = "login")]
        console: bool,
        /// An environment variable the agent runs with, over the inherited
        /// environment, its sign-in included; repeat it for more, a later
        /// one of the same name winning.
        #[arg(long = "env", value_name = "NAME=VALUE", value_parser = env_pair)]
        env: Vec<(OsString, OsString)>,
        /// More arguments for Claude Code.
        #[arg(last = true)]
        args: Vec<OsString>,
    },
    /// Codex, driven through its app server.
    Codex {
        /// The model Codex uses; its configuration decides without one.
        #[arg(long)]
        model: Option<String>,
        /// A Codex thread the first new ACP session continues.
        #[arg(long)]
        resume: Option<String>,
        /// The `codex` program.
        #[arg(long, default_value = "codex")]
        codex: PathBuf,
        /// The directory Codex keeps its login, configuration and threads in
        /// (`CODEX_HOME`), over one `--env` names.
        #[arg(long, value_name = "DIR")]
        codex_home: Option<PathBuf>,
        /// Sign Codex in (`codex login`) in this terminal and exit, instead
        /// of serving ACP. ACP clients run this for the adapter's terminal
        /// login methods.
        #[arg(long)]
        login: bool,
        /// With `--login`, sign in by a code entered on another device.
        #[arg(long, requires = "login")]
        device_auth: bool,
        /// An environment variable the agent runs with, over the inherited
        /// environment, its sign-in included; repeat it for more, a later
        /// one of the same name winning.
        #[arg(long = "env", value_name = "NAME=VALUE", value_parser = env_pair)]
        env: Vec<(OsString, OsString)>,
        /// More arguments for Codex, before `app-server`.
        #[arg(last = true)]
        args: Vec<OsString>,
    },
    /// Gemini CLI, run in its ACP mode.
    Gemini {
        /// The `gemini` program.
        #[arg(long, default_value = "gemini")]
        gemini: PathBuf,
        /// An environment variable the agent runs with, over the inherited
        /// environment, its sign-in included; repeat it for more, a later
        /// one of the same name winning.
        #[arg(long = "env", value_name = "NAME=VALUE", value_parser = env_pair)]
        env: Vec<(OsString, OsString)>,
        /// More arguments for Gemini CLI, after `--acp`.
        #[arg(last = true)]
        args: Vec<OsString>,
    },
    /// OpenCode, which speaks ACP itself (`opencode acp`).
    #[command(name = "opencode")]
    OpenCode {
        /// The `opencode` program.
        #[arg(long, default_value = "opencode")]
        opencode: PathBuf,
        /// An environment variable the agent runs with, over the inherited
        /// environment, its sign-in included; repeat it for more, a later
        /// one of the same name winning.
        #[arg(long = "env", value_name = "NAME=VALUE", value_parser = env_pair)]
        env: Vec<(OsString, OsString)>,
        /// More arguments for `opencode acp`.
        #[arg(last = true)]
        args: Vec<OsString>,
    },
    /// An agent that speaks ACP itself, run behind the adapter:
    /// `acp -- <command> <args>…`.
    Acp {
        /// Sign the agent in with its terminal method of this id, in this
        /// terminal, and exit, instead of serving ACP. ACP clients run this
        /// for the agent's terminal login methods the adapter offers.
        #[arg(long, value_name = "METHOD")]
        login: Option<String>,
        /// An environment variable the agent runs with, over the inherited
        /// environment, its sign-in included; repeat it for more, a later
        /// one of the same name winning.
        #[arg(long = "env", value_name = "NAME=VALUE", value_parser = env_pair)]
        env: Vec<(OsString, OsString)>,
        /// The agent's command and the arguments that make it speak ACP.
        #[arg(last = true, required = true)]
        command: Vec<OsString>,
    },
    /// Goose, through its own ACP (`goose acp`).
    Goose {
        /// The `goose` program.
        #[arg(long, default_value = "goose")]
        goose: PathBuf,
        /// Set Goose up (`goose configure`) in this terminal and exit,
        /// instead of serving ACP. ACP clients run this for the adapter's
        /// terminal login method.
        #[arg(long)]
        login: bool,
        /// An environment variable the agent runs with, over the inherited
        /// environment, its sign-in included; repeat it for more, a later
        /// one of the same name winning.
        #[arg(long = "env", value_name = "NAME=VALUE", value_parser = env_pair)]
        env: Vec<(OsString, OsString)>,
        /// More arguments for Goose, after `acp`.
        #[arg(last = true)]
        args: Vec<OsString>,
    },
    /// Pi, driven through its RPC mode.
    Pi {
        /// The model Pi uses, as `pi --model` takes it; its settings decide
        /// without one.
        #[arg(long)]
        model: Option<String>,
        /// The thinking level Pi starts with, as `pi --thinking` takes it.
        #[arg(long)]
        thinking: Option<String>,
        /// Where Pi keeps its sessions; Pi's own default without one.
        #[arg(long)]
        session_dir: Option<PathBuf>,
        /// The `pi` program.
        #[arg(long, default_value = "pi")]
        pi: PathBuf,
        /// An environment variable the agent runs with, over the inherited
        /// environment, its sign-in included; repeat it for more, a later
        /// one of the same name winning.
        #[arg(long = "env", value_name = "NAME=VALUE", value_parser = env_pair)]
        env: Vec<(OsString, OsString)>,
        /// More arguments for Pi.
        #[arg(last = true)]
        args: Vec<OsString>,
    },
    /// Qwen Code, run in its ACP mode (`qwen --acp`).
    Qwen {
        /// The `qwen` program.
        #[arg(long, default_value = "qwen")]
        qwen: PathBuf,
        /// Sign Qwen Code in with its terminal method of this id, in this
        /// terminal, and exit, instead of serving ACP. ACP clients run this
        /// for the login methods the adapter offers.
        #[arg(long, value_name = "METHOD")]
        login: Option<String>,
        /// An environment variable the agent runs with, over the inherited
        /// environment, its sign-in included; repeat it for more, a later
        /// one of the same name winning.
        #[arg(long = "env", value_name = "NAME=VALUE", value_parser = env_pair)]
        env: Vec<(OsString, OsString)>,
        /// More arguments for Qwen Code, after `--acp`.
        #[arg(last = true)]
        args: Vec<OsString>,
    },
    /// Serves Claude Code's permission prompt tool, relaying to the adapter
    /// at the address given. Claude Code starts this itself.
    #[command(name = PERMISSION_TOOL, hide = true)]
    PermissionTool { address: String },
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let cli = Cli::parse_from(login_first(std::env::args_os().collect()));
    if let Some(Agent::Antigravity {
        agy,
        login: true,
        env,
        args,
    }) = &cli.agent
    {
        let mut config = acp_adapter::antigravity::config(args.iter().cloned());
        config.program = agy.clone();
        config.env = env.clone();
        let command = acp_adapter::antigravity::login_command(&config);
        return match tokio::process::Command::from(command).status().await {
            Ok(status) if status.success() => ExitCode::SUCCESS,
            Ok(status) => {
                eprintln!("acp-adapter: Antigravity sign-in failed: {status}");
                ExitCode::FAILURE
            }
            Err(error) => {
                eprintln!("acp-adapter: could not run {}: {error}", agy.display());
                ExitCode::FAILURE
            }
        };
    }
    if let Some(Agent::Claude {
        login: true,
        console,
        claude: program,
        env,
        ..
    }) = &cli.agent
    {
        let mut config = ClaudeConfig::new(Vec::new());
        config.program = program.clone();
        config.env = env.clone();
        return login(config.login_command(*console)).await;
    }
    if let Some(Agent::Codex {
        login: true,
        device_auth,
        codex: program,
        codex_home,
        env,
        ..
    }) = &cli.agent
    {
        let mut config = CodexConfig::new();
        config.program = program.clone();
        config.home = codex_home.clone();
        config.env = env.clone();
        return login(config.login_command(*device_auth)).await;
    }
    if let Some(Agent::Goose {
        login: true,
        goose: program,
        env,
        ..
    }) = &cli.agent
    {
        let mut config = GooseConfig::new();
        config.program = program.clone();
        config.env = env.clone();
        return login(config.login_command()).await;
    }
    if let Some(Agent::Qwen {
        login: Some(method),
        qwen: program,
        env,
        args,
    }) = &cli.agent
    {
        let mut config = acp_adapter::qwen::config(args.iter().cloned());
        config.program = program.clone();
        config.env = env.clone();
        return agent_login(&config, method).await;
    }
    if let Some(Agent::Acp {
        login: Some(method),
        env,
        command,
    }) = &cli.agent
    {
        let (program, args) = command.split_first().expect("required by clap");
        let mut config = acp_adapter::WrapConfig::new(program, args.iter().cloned());
        config.env = env.clone();
        return agent_login(&config, method).await;
    }
    let result = match (cli.wrap, cli.agent) {
        (true, _) => {
            let (program, args) = cli.command.split_first().expect("required by clap");
            let agent = acp_adapter::wrap::wrap(program, args.iter().cloned());
            ConnectTo::<Client>::connect_to(agent, Stdio::new())
                .await
                .map_or_else(ended, Ok)
        }
        (false, Some(Agent::PermissionTool { address })) => {
            claude::permission::serve(&address, tokio::io::stdin(), tokio::io::stdout())
                .await
                .map_err(|error| error.to_string())
        }
        (
            false,
            Some(Agent::Claude {
                model,
                resume,
                permission_mode,
                claude: program,
                env,
                args,
                ..
            }),
        ) => match std::env::current_exe() {
            Ok(exe) => {
                let mut config = ClaudeConfig::new(vec![exe.into(), PERMISSION_TOOL.into()]);
                config.program = program;
                config.model = model;
                config.resume = resume;
                config.permission_mode = permission_mode;
                config.args = args;
                config.env = env;
                config.login_methods = claude::auth::login_methods(&[]);
                claude::adapter(config)
                    .connect_to(Stdio::new())
                    .await
                    .map_or_else(ended, Ok)
            }
            Err(error) => Err(format!("could not find this program: {error}")),
        },
        (
            false,
            Some(Agent::Codex {
                model,
                resume,
                codex: program,
                codex_home,
                env,
                args,
                ..
            }),
        ) => {
            let mut config = CodexConfig::new();
            config.program = program;
            config.model = model;
            config.resume = resume;
            config.args = args;
            config.home = codex_home;
            config.env = env;
            config.login_methods = codex::auth::login_methods(&[]);
            codex::adapter(config)
                .connect_to(Stdio::new())
                .await
                .map_or_else(ended, Ok)
        }
        (
            false,
            Some(Agent::Gemini {
                gemini: program,
                env,
                args,
            }),
        ) => {
            let mut config = GeminiConfig::new();
            config.program = program;
            config.args = args;
            config.env = env;
            match gemini::adapter(config).await {
                Ok(agent) => agent.connect_to(Stdio::new()).await.map_or_else(ended, Ok),
                Err(error) => Err(error.to_string()),
            }
        }
        (
            false,
            Some(Agent::OpenCode {
                opencode: program,
                env,
                args,
            }),
        ) => {
            let config = OpenCodeConfig { program, args, env };
            match acp_adapter::opencode::adapter(config).await {
                Ok(agent) => agent.connect_to(Stdio::new()).await.map_or_else(ended, Ok),
                Err(error) => Err(error.to_string()),
            }
        }
        (false, Some(Agent::Acp { command, env, .. })) => {
            let (program, args) = command.split_first().expect("required by clap");
            let mut config = acp_adapter::WrapConfig::new(program, args.iter().cloned());
            config.login_prefix = Some(Vec::new());
            config.env = env;
            serve_wrapped(config).await
        }
        (
            false,
            Some(Agent::Goose {
                goose: program,
                env,
                args,
                ..
            }),
        ) => {
            let mut config = GooseConfig::new();
            config.program = program;
            config.args = args;
            config.env = env;
            config.login_methods = goose::auth::login_methods(&[]);
            match goose::adapter(config).await {
                Ok(agent) => agent.connect_to(Stdio::new()).await.map_or_else(ended, Ok),
                Err(error) => Err(error.to_string()),
            }
        }
        (
            false,
            Some(Agent::Pi {
                model,
                thinking,
                session_dir,
                pi: program,
                env,
                args,
            }),
        ) => {
            let mut config = PiConfig::new();
            config.program = program;
            config.model = model;
            config.thinking = thinking;
            config.session_dir = session_dir;
            config.args = args;
            config.env = env;
            pi::adapter(config)
                .connect_to(Stdio::new())
                .await
                .map_or_else(ended, Ok)
        }
        (false, Some(Agent::Qwen { qwen, env, args, .. })) => {
            let mut config = acp_adapter::qwen::config(args);
            config.program = qwen;
            config.login_prefix = Some(Vec::new());
            config.env = env;
            serve_wrapped(config).await
        }
        (false, Some(Agent::Antigravity { agy, env, args, .. })) => {
            let mut config = acp_adapter::antigravity::config(args);
            config.program = agy;
            config.env = env;
            config.login_methods = vec![
                acp_adapter::acp::v1::schema::AuthMethodTerminal::new(
                    "terminal-login", "Log in from the terminal",
                ).args(vec!["--login".to_string()]),
            ];
            match acp_adapter::antigravity::adapter(config).await {
                Ok(agent) => agent.connect_to(Stdio::new()).await.map_or_else(ended, Ok),
                Err(error) => Err(error.to_string()),
            }
        }
        (false, None) => Err(
            "name an agent (`acp-adapter claude`, `acp-adapter codex`, `acp-adapter gemini`, `acp-adapter goose`, `acp-adapter pi`, `acp-adapter opencode`, `acp-adapter qwen`, `acp-adapter antigravity`, `acp-adapter acp -- <command>`) or `--wrap -- <command>`"
                .into(),
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("acp-adapter: {error}");
            ExitCode::FAILURE
        }
    }
}

/// What a connection error comes to: none when the client went away, as a
/// client may close its end while the adapter still writes the last updates
/// of a turn; the error otherwise.
fn ended(error: acp_adapter::acp::Error) -> Result<(), String> {
    // The SDK keeps only the text of the IO error, so it is matched by the
    // operating system's own wording of a closed pipe.
    let closed: &[i32] = if cfg!(windows) { &[109, 232] } else { &[32] };
    let text = error.to_string();
    if closed
        .iter()
        .any(|code| text.contains(&std::io::Error::from_raw_os_error(*code).to_string()))
    {
        Ok(())
    } else {
        Err(text)
    }
}

/// Serves an agent that speaks ACP behind the adapter.
async fn serve_wrapped(config: acp_adapter::WrapConfig) -> Result<(), String> {
    match acp_adapter::wrap::adapter(config).await {
        Ok(agent) => agent.connect_to(Stdio::new()).await.map_or_else(ended, Ok),
        Err(error) => Err(error.to_string()),
    }
}

/// Runs the terminal sign-in `method` an agent that speaks ACP advertises,
/// in this terminal, and exits as it did.
async fn agent_login(config: &acp_adapter::WrapConfig, method: &str) -> ExitCode {
    match acp_adapter::wrap::login_command(config, method).await {
        Ok(command) => login(command).await,
        Err(error) => {
            eprintln!("acp-adapter: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Runs an agent's own login in this terminal and exits as it did.
async fn login(command: LoginCommand) -> ExitCode {
    let LoginCommand { program, args, .. } = &command;
    match tokio::process::Command::from(command.command())
        .status()
        .await
    {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => {
            eprintln!(
                "acp-adapter: `{} {}` failed: {status}",
                program.display(),
                args.join(" ")
            );
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("acp-adapter: could not run {}: {error}", program.display());
            ExitCode::FAILURE
        }
    }
}

/// A `NAME=VALUE` of `--env`: the name runs to the first `=`, so a value may
/// hold more.
fn env_pair(pair: &str) -> Result<(OsString, OsString), String> {
    match pair.split_once('=') {
        Some((name, value)) if !name.is_empty() => Ok((name.into(), value.into())),
        _ => Err(format!("`{pair}` is not NAME=VALUE")),
    }
}

/// The arguments with a login a client appended moved before the agent's own.
/// A client signs in by appending a login method's arguments to the command
/// it starts the adapter with; when that command ends in `-- <agent args>…`,
/// they land after the `--`, where they would go to the agent. An agent run
/// with `--wrap` offers its own login methods, so its arguments stay as they are.
/// An agent that speaks ACP behind the adapter signs in with `--login=<id>`.
fn login_first(mut args: Vec<OsString>) -> Vec<OsString> {
    if args
        .get(1)
        .is_some_and(|agent| agent == "acp" || agent == "qwen")
    {
        if let Some(dash) = args.iter().position(|arg| arg == "--")
            && args
                .last()
                .and_then(|arg| arg.to_str())
                .is_some_and(|arg| arg.starts_with("--login="))
            && dash + 1 < args.len()
        {
            let login = args.pop().expect("just looked at");
            args.insert(dash, login);
        }
        return args;
    }
    if !args.get(1).is_some_and(|agent| {
        agent == "claude" || agent == "codex" || agent == "goose" || agent == "antigravity"
    }) {
        return args;
    }
    let Some(dash) = args.iter().position(|arg| arg == "--") else {
        return args;
    };
    let tail = &args[dash + 1..];
    let login = [
        ["--login"].as_slice(),
        &["--login", "--console"],
        &["--login", "--device-auth"],
    ]
    .into_iter()
    .filter(|login| tail.len() >= login.len() && tail[tail.len() - login.len()..] == **login)
    .map(<[&str]>::len)
    .max();
    if let Some(len) = login {
        let moved: Vec<OsString> = args.drain(args.len() - len..).collect();
        args.splice(dash..dash, moved);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_takes_a_model_and_a_session_to_resume() {
        let cli =
            Cli::try_parse_from(["acp-adapter", "claude", "--model", "opus", "--resume", "s1"])
                .unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Claude { model: Some(model), resume: Some(resume), .. })
                if model == "opus" && resume == "s1"
        ));
    }

    #[test]
    fn every_agent_takes_its_environment_as_name_value_pairs_in_the_order_given() {
        for agent in [
            &["claude"][..],
            &["codex"],
            &["gemini"],
            &["opencode"],
            &["goose"],
            &["pi"],
            &["qwen"],
            &["antigravity"],
            &["acp", "--", "agent"],
        ] {
            let (name, rest) = agent.split_first().unwrap();
            let cli = Cli::try_parse_from(
                [
                    "acp-adapter",
                    name,
                    "--env",
                    "A=1",
                    "--env",
                    "B=x=y",
                    "--env",
                    "A=2",
                ]
                .into_iter()
                .chain(rest.iter().copied()),
            )
            .unwrap();
            let env = match cli.agent.unwrap() {
                Agent::Antigravity { env, .. }
                | Agent::Claude { env, .. }
                | Agent::Codex { env, .. }
                | Agent::Gemini { env, .. }
                | Agent::OpenCode { env, .. }
                | Agent::Goose { env, .. }
                | Agent::Pi { env, .. }
                | Agent::Qwen { env, .. }
                | Agent::Acp { env, .. } => env,
                Agent::PermissionTool { .. } => unreachable!(),
            };
            let env: Vec<(&str, &str)> = env
                .iter()
                .map(|(name, value)| (name.to_str().unwrap(), value.to_str().unwrap()))
                .collect();
            assert_eq!(env, [("A", "1"), ("B", "x=y"), ("A", "2")], "{name}");
        }
    }

    #[test]
    fn an_environment_variable_without_a_name_is_refused() {
        for pair in ["A", "=1", ""] {
            assert!(
                Cli::try_parse_from(["acp-adapter", "claude", "--env", pair]).is_err(),
                "{pair}"
            );
        }
        assert!(Cli::try_parse_from(["acp-adapter", "claude", "--env", "A="]).is_ok());
    }

    #[test]
    fn codex_takes_a_home_of_its_own() {
        let cli =
            Cli::try_parse_from(["acp-adapter", "codex", "--codex-home", "/work/codex"]).unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Codex { codex_home: Some(home), .. }) if home == std::path::Path::new("/work/codex")
        ));
    }

    #[test]
    fn a_login_can_be_for_the_console_but_the_console_alone_is_refused() {
        let cli = Cli::try_parse_from(["acp-adapter", "claude", "--login", "--console"]).unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Claude {
                login: true,
                console: true,
                ..
            })
        ));
        assert!(Cli::try_parse_from(["acp-adapter", "claude", "--console"]).is_err());
    }

    #[test]
    fn wrap_takes_the_agent_s_command_after_a_double_dash() {
        let cli = Cli::try_parse_from(["acp-adapter", "--wrap", "--", "gemini", "--acp"]).unwrap();
        assert!(cli.wrap);
        assert_eq!(cli.command, ["gemini", "--acp"]);
    }

    #[test]
    fn acp_takes_the_agent_s_command_after_a_double_dash() {
        let cli = Cli::try_parse_from(["acp-adapter", "acp", "--", "gemini", "--experimental-acp"])
            .unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Acp { command, login: None, .. }) if command == ["gemini", "--experimental-acp"]
        ));
    }

    #[test]
    fn qwen_takes_its_program_and_its_own_arguments_after_a_double_dash() {
        let cli = Cli::try_parse_from([
            "acp-adapter",
            "qwen",
            "--qwen",
            "/opt/qwen",
            "--",
            "--model",
            "qwen3-coder-plus",
        ])
        .unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Qwen { qwen, login: None, args, .. })
                if qwen.as_os_str() == "/opt/qwen" && args == ["--model", "qwen3-coder-plus"]
        ));
        let cli = Cli::try_parse_from(["acp-adapter", "qwen"]).unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Qwen { qwen, args, .. }) if qwen.as_os_str() == "qwen" && args.is_empty()
        ));
    }

    #[test]
    fn an_agent_s_own_sign_in_appended_after_its_arguments_still_signs_in() {
        let args = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
        let cli = Cli::try_parse_from(login_first(args(&[
            "acp-adapter",
            "qwen",
            "--",
            "--model",
            "m",
            "--login=openai",
        ])))
        .unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Qwen { login: Some(login), args, .. })
                if login == "openai" && args == ["--model", "m"]
        ));
        let cli = Cli::try_parse_from(login_first(args(&[
            "acp-adapter",
            "acp",
            "--",
            "qwen",
            "--acp",
            "--login=openai",
        ])))
        .unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Acp { login: Some(login), command, .. })
                if login == "openai" && command == ["qwen", "--acp"]
        ));
    }

    #[test]
    fn goose_takes_its_program_and_its_own_arguments() {
        let cli = Cli::try_parse_from([
            "acp-adapter",
            "goose",
            "--goose",
            "/opt/goose",
            "--",
            "--with-builtin",
            "developer",
        ])
        .unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Goose { goose, login: false, args, .. })
                if goose == std::path::Path::new("/opt/goose") && args == ["--with-builtin", "developer"]
        ));
    }

    #[test]
    fn a_goose_login_a_client_appends_after_goose_s_own_arguments_still_configures_it() {
        let args = [
            "acp-adapter",
            "goose",
            "--",
            "--with-builtin",
            "developer",
            "--login",
        ]
        .map(OsString::from)
        .to_vec();
        let cli = Cli::try_parse_from(login_first(args)).unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Goose { login: true, args, .. }) if args == ["--with-builtin", "developer"]
        ));
    }

    #[test]
    fn opencode_takes_its_program_and_the_arguments_after_a_double_dash() {
        let cli = Cli::try_parse_from([
            "acp-adapter",
            "opencode",
            "--opencode",
            "/opt/opencode",
            "--",
            "--print-logs",
        ])
        .unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::OpenCode { opencode, args, .. })
                if opencode == std::path::Path::new("/opt/opencode") && args == ["--print-logs"]
        ));
        let bare = Cli::try_parse_from(["acp-adapter", "opencode"]).unwrap();
        assert!(matches!(
            bare.agent,
            Some(Agent::OpenCode { opencode, args, .. })
                if opencode == std::path::Path::new("opencode") && args.is_empty()
        ));
    }

    #[test]
    fn gemini_takes_its_program_and_its_own_arguments_after_a_double_dash() {
        let cli = Cli::try_parse_from([
            "acp-adapter",
            "gemini",
            "--gemini",
            "/opt/gemini",
            "--",
            "--model",
            "gemini-2.5-pro",
        ])
        .unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Gemini { gemini, args, .. })
                if gemini == std::path::Path::new("/opt/gemini") && args == ["--model", "gemini-2.5-pro"]
        ));
        let cli = Cli::try_parse_from(["acp-adapter", "gemini"]).unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Gemini { gemini, args, .. }) if gemini == std::path::Path::new("gemini") && args.is_empty()
        ));
    }

    #[test]
    fn acp_without_a_command_is_refused() {
        assert!(Cli::try_parse_from(["acp-adapter", "acp"]).is_err());
        assert!(Cli::try_parse_from(["acp-adapter", "acp", "--"]).is_err());
    }

    #[test]
    fn wrap_without_a_command_is_refused() {
        assert!(Cli::try_parse_from(["acp-adapter", "--wrap"]).is_err());
    }

    #[test]
    fn wrap_and_an_agent_together_are_refused() {
        assert!(Cli::try_parse_from(["acp-adapter", "--wrap", "claude"]).is_err());
    }

    #[test]
    fn codex_takes_a_model_a_thread_to_resume_and_its_own_arguments() {
        let cli = Cli::try_parse_from([
            "acp-adapter",
            "codex",
            "--model",
            "gpt-5.5",
            "--resume",
            "thr-1",
            "--",
            "-c",
            "model_reasoning_effort=high",
        ])
        .unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Codex { model: Some(model), resume: Some(resume), args, .. })
                if model == "gpt-5.5" && resume == "thr-1" && args.len() == 2
        ));
    }

    #[test]
    fn pi_takes_a_model_a_thinking_level_a_session_directory_and_its_own_arguments() {
        let cli = Cli::try_parse_from([
            "acp-adapter",
            "pi",
            "--model",
            "anthropic/claude-sonnet-4-5",
            "--thinking",
            "high",
            "--session-dir",
            "/sessions",
            "--",
            "--no-skills",
        ])
        .unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Pi { model: Some(model), thinking: Some(thinking), session_dir: Some(dir), args, .. })
                if model == "anthropic/claude-sonnet-4-5" && thinking == "high"
                    && dir == std::path::Path::new("/sessions") && args == ["--no-skills"]
        ));
    }

    #[test]
    fn a_codex_login_can_be_by_device_code_but_the_device_alone_is_refused() {
        let cli =
            Cli::try_parse_from(["acp-adapter", "codex", "--login", "--device-auth"]).unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Codex {
                login: true,
                device_auth: true,
                ..
            })
        ));
        assert!(Cli::try_parse_from(["acp-adapter", "codex", "--device-auth"]).is_err());
    }

    #[test]
    fn login_arguments_a_client_appends_after_the_agent_s_own_arguments_still_sign_in() {
        let args = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
        let cli = Cli::try_parse_from(login_first(args(&[
            "acp-adapter",
            "codex",
            "--",
            "-c",
            "x=1",
            "--login",
            "--device-auth",
        ])))
        .unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Codex { login: true, device_auth: true, args, .. }) if args == ["-c", "x=1"]
        ));
        let cli = Cli::try_parse_from(login_first(args(&[
            "acp-adapter",
            "claude",
            "--",
            "--verbose",
            "--login",
        ])))
        .unwrap();
        assert!(matches!(
            cli.agent,
            Some(Agent::Claude { login: true, console: false, args, .. }) if args == ["--verbose"]
        ));
        let kept = args(&["acp-adapter", "codex", "--", "--login", "x"]);
        assert_eq!(
            login_first(kept.clone()),
            kept,
            "only a trailing login moves"
        );
        let wrapped = args(&["acp-adapter", "--wrap", "--", "gemini", "--acp", "--login"]);
        assert_eq!(
            login_first(wrapped.clone()),
            wrapped,
            "a wrapped agent signs in itself"
        );
    }
}
