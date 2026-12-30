//! What a session's agent left running ends with the session, whichever way
//! the program is made to end it.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The program serving a stand-in for Codex, with a v2 client's session open.
struct Program {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    log: PathBuf,
    asked: u64,
    session: Value,
    _dir: tempfile::TempDir,
}

impl Program {
    /// Starts it, with `args` for the stand-in, and opens a session.
    fn start(args: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let fake = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../acp-adapter/tests/fixtures/codex/fake-codex");
        let mut child = Command::new(env!("CARGO_BIN_EXE_acp-adapter"))
            .args(["codex", "--codex"])
            .arg(fake)
            .args(["--", "--log"])
            .arg(&log)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut program = Self {
            stdin: child.stdin.take(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            log,
            asked: 0,
            session: Value::Null,
            _dir: dir,
        };
        program.ask(
            "initialize",
            json!({ "protocolVersion": 2, "info": { "name": "test", "version": "0" }, "capabilities": {} }),
        );
        let created = program.ask("session/new", json!({ "cwd": program.cwd() }));
        program.session = created["sessionId"].clone();
        program
    }

    fn cwd(&self) -> PathBuf {
        self.log.parent().unwrap().to_path_buf()
    }

    fn send(&mut self, method: &str, params: Value) {
        self.asked += 1;
        let request =
            json!({ "jsonrpc": "2.0", "id": self.asked, "method": method, "params": params });
        writeln!(self.stdin.as_mut().unwrap(), "{request}").unwrap();
    }

    /// The result of request `method`, skipping what else is told meanwhile.
    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.send(method, params);
        loop {
            let message = self.read();
            if message["id"] == self.asked {
                assert!(message["error"].is_null(), "{method}: {message}");
                break message["result"].clone();
            }
        }
    }

    fn read(&mut self) -> Value {
        let mut line = String::new();
        let read = self.stdout.read_line(&mut line).unwrap();
        assert!(read > 0, "the program ended early");
        serde_json::from_str(&line).unwrap()
    }

    fn prompt(&self, text: &str) -> Value {
        json!({ "sessionId": self.session, "prompt": [{ "type": "text", "text": text }] })
    }

    /// Has the agent leave a command running, and gives the command.
    fn leave_command(&mut self) -> LeftCommand {
        self.ask("session/prompt", self.prompt("leave"));
        let by = Instant::now() + Duration::from_secs(10);
        loop {
            let left = self
                .logged()
                .iter()
                .find_map(|line| line.strip_prefix("left ").map(String::from));
            if let Some(pid) = left {
                let command = LeftCommand(pid);
                assert!(command.runs());
                return command;
            }
            assert!(Instant::now() < by, "no command was left running");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn logged(&self) -> Vec<String> {
        let log = std::fs::read_to_string(&self.log).unwrap_or_default();
        log.lines().map(String::from).collect()
    }

    fn close(&mut self) {
        self.ask("session/close", json!({ "sessionId": self.session }));
    }

    fn close_stdin(&mut self) {
        drop(self.stdin.take());
    }

    fn wait(&mut self) {
        self.child.wait().unwrap();
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A command the agent left running, ended with the test whatever it shows.
struct LeftCommand(String);

impl LeftCommand {
    fn signal(&self, signal: &str) -> bool {
        Command::new("kill")
            .args([signal, &self.0])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    }

    fn runs(&self) -> bool {
        self.signal("-0")
    }

    /// Whether it ends soon, for an end nothing tells of.
    fn ends_soon(&self) -> bool {
        let by = Instant::now() + Duration::from_secs(10);
        while self.runs() {
            if Instant::now() > by {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }
}

impl Drop for LeftCommand {
    fn drop(&mut self) {
        if self.runs() {
            self.signal("-KILL");
        }
    }
}

#[test]
fn a_command_codex_left_running_has_ended_once_the_close_of_its_session_is_answered() {
    let mut program = Program::start(&[]);
    let command = program.leave_command();
    program.close();
    assert!(!command.runs());
}

#[test]
fn a_command_codex_left_running_has_ended_once_the_program_whose_input_closed_ends() {
    let mut program = Program::start(&[]);
    let command = program.leave_command();
    program.close_stdin();
    program.wait();
    assert!(!command.runs());
}

#[test]
fn a_command_codex_left_running_ends_when_the_program_is_terminated() {
    let mut program = Program::start(&[]);
    let command = program.leave_command();
    let terminated = Command::new("kill")
        .args(["-TERM", &program.child.id().to_string()])
        .status()
        .unwrap();
    assert!(terminated.success());
    program.wait();
    assert!(command.ends_soon());
}

#[test]
fn a_codex_that_does_not_end_by_itself_is_ended_with_its_commands_when_its_session_closes() {
    let mut program = Program::start(&["--hangs"]);
    let command = program.leave_command();
    let asked = Instant::now();
    program.close();
    assert!(asked.elapsed() < Duration::from_secs(8));
    assert!(command.ends_soon());
}

#[test]
fn a_codex_that_does_not_end_by_itself_does_not_keep_a_program_whose_input_closed() {
    let mut program = Program::start(&["--hangs"]);
    let command = program.leave_command();
    let closed = Instant::now();
    program.close_stdin();
    program.wait();
    assert!(closed.elapsed() < Duration::from_secs(8));
    assert!(command.ends_soon());
}

#[test]
fn a_codex_that_stopped_reading_is_ended_with_its_commands_when_its_session_closes() {
    let mut program = Program::start(&[]);
    let command = program.leave_command();
    program.ask("session/prompt", program.prompt("deaf"));
    // More than a pipe holds, so that writing it does not end.
    program.send("session/prompt", program.prompt(&"long ".repeat(200_000)));
    program.close();
    assert!(command.ends_soon());
}

#[test]
fn a_session_resumed_after_its_close_is_opened_once_its_codex_has_ended() {
    let mut program = Program::start(&[]);
    let _command = program.leave_command();
    program.close();
    let (session, cwd) = (program.session.clone(), program.cwd());
    program.ask(
        "session/resume",
        json!({ "sessionId": session, "cwd": cwd }),
    );
    let logged = program.logged();
    let at = |line: &str| logged.iter().position(|logged| logged == line);
    assert!(
        at("ended").unwrap() < at("thread/resume").unwrap(),
        "{logged:?}"
    );
}
