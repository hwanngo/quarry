//! Running a program this host trusts less than itself.
//!
//! Two features need it — a model backed by a CLI, and an operator's own
//! guardrail script — and both hand a prompt or a query to a program that
//! may reach the network. The rules below are the same for each, written
//! once so they cannot drift apart:
//!
//!   - no shell, so nothing in a payload can become a command;
//!   - the payload on stdin, never in an argument, because arguments are
//!     readable through `ps` and a payload starting with `--` would be
//!     read as a flag;
//!   - the environment cleared, then named variables put back, with the
//!     ones holding Quarry's own secrets refused outright;
//!   - a working directory that is not the server's;
//!   - a timeout that kills, and a cap on how much the program may print.
//!
//! Having one copy matters more than the lines it saves: these rules are
//! only worth anything while every one of them holds, and two
//! implementations of them would agree right up until one was edited.

use std::process::Stdio;
use std::time::Duration;

use quarry_core::{CliConfig, DockerConfig, NEVER_PASS_ENV};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// What went wrong before the program could answer.
///
/// Deliberately not a `QuarryError`: whether a command that will not start
/// is an unreachable provider or a failed guardrail depends on why it was
/// being run, and only the caller knows that.
#[derive(Debug)]
pub enum ProcessError {
    /// The program could not be started at all — usually a PATH that the
    /// service does not share with the operator's shell.
    CouldNotStart {
        command: String,
        source: std::io::Error,
    },
    /// Waiting on it failed.
    Failed {
        command: String,
        source: std::io::Error,
    },
    TimedOut {
        command: String,
        after: Duration,
    },
    TooMuchOutput {
        command: String,
        bytes: usize,
        cap: usize,
    },
    /// The configuration named a variable that must never leave this
    /// process. Refused here as well as at load time, because a config
    /// assembled in code never passes through validation.
    RefusedEnv {
        name: String,
    },
}

impl std::fmt::Display for ProcessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CouldNotStart { command, source } => {
                write!(f, "could not start `{command}`: {source}")
            }
            Self::Failed { command, source } => write!(f, "`{command}` failed: {source}"),
            Self::TimedOut { command, after } => {
                write!(f, "`{command}` did not finish within {after:?}")
            }
            Self::TooMuchOutput {
                command,
                bytes,
                cap,
            } => {
                write!(f, "`{command}` printed {bytes} bytes, over the {cap} cap")
            }
            Self::RefusedEnv { name } => write!(
                f,
                "refused to pass {name} to a subprocess; it holds a secret this \
                 process must never share"
            ),
        }
    }
}

impl std::error::Error for ProcessError {}

/// What the program said.
#[derive(Debug)]
pub struct Completed {
    pub stdout: String,
    pub stderr: String,
    pub success: bool,
    pub code: Option<i32>,
}

impl Completed {
    /// Both streams, joined, for a message about why a run failed.
    ///
    /// Which one carries the reason is up to the program: `claude -p` exits
    /// 1 with an empty stderr and the reason in its stdout JSON, so reading
    /// stderr alone loses the only useful line.
    pub fn reason(&self) -> String {
        let joined = [self.stderr.trim(), self.stdout.trim()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" / ");
        if joined.is_empty() {
            "nothing".to_string()
        } else {
            joined
        }
    }
}

/// Build the process without running it, so a test can read the command
/// line and a caller can see what it is about to do.
pub fn build(cli: &CliConfig, args: &[String]) -> Result<Command, ProcessError> {
    let mut command = match &cli.docker {
        None => {
            let mut c = Command::new(&cli.command);
            c.args(args);
            c
        }
        Some(d) => docker_command(cli, d, args),
    };

    command.env_clear();
    for name in &cli.env {
        if NEVER_PASS_ENV.iter().any(|d| d.eq_ignore_ascii_case(name)) {
            return Err(ProcessError::RefusedEnv { name: name.clone() });
        }
        if let Ok(value) = std::env::var(name) {
            command.env(name, value);
        }
    }

    match &cli.workdir {
        Some(dir) => command.current_dir(dir),
        None => command.current_dir(std::env::temp_dir()),
    };

    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    Ok(command)
}

/// `docker run` wrapping the configured command.
fn docker_command(cli: &CliConfig, d: &DockerConfig, args: &[String]) -> Command {
    let mut c = Command::new("docker");
    // --rm so a run leaves nothing behind; -i because the payload arrives
    // on stdin and the container must keep it open.
    c.args(["run", "--rm", "-i"]);
    if d.read_only {
        c.arg("--read-only");
    }
    if let Some(n) = &d.network {
        c.arg(format!("--network={n}"));
    }
    if let Some(m) = &d.memory {
        c.arg(format!("--memory={m}"));
    }
    if let Some(cpus) = &d.cpus {
        c.arg(format!("--cpus={cpus}"));
    }
    for m in &d.mounts {
        c.arg("-v").arg(m);
    }
    // Named, not valued: `docker run -e NAME` forwards it from our own
    // environment, so no secret is written where `ps` can read it.
    for name in &cli.env {
        c.arg("-e").arg(name);
    }
    c.arg(&d.image);
    c.arg(&cli.command).args(args);
    c
}

/// `ETXTBSY`: the same number on Linux and macOS.
const TEXT_FILE_BUSY: i32 = 26;

/// Start it, trying again while the program file is "busy".
///
/// Exec fails with `ETXTBSY` while any process holds the file open for
/// writing. A script written a moment ago is in that state for as long as
/// some other thread's child is between `fork` and `exec`, because that
/// child inherited the writer's descriptor and closes it only on `exec`.
/// The window is microseconds and passes by itself, so waiting it out is
/// the fix: Cargo does the same. A file that stays busy is still an error,
/// after about 300 ms.
async fn spawn(command: &mut Command) -> std::io::Result<tokio::process::Child> {
    let mut wait = Duration::from_millis(5);
    for _ in 0..6 {
        match command.spawn() {
            Err(e) if e.raw_os_error() == Some(TEXT_FILE_BUSY) => {
                tokio::time::sleep(wait).await;
                wait *= 2;
            }
            started => return started,
        }
    }
    command.spawn()
}

/// Run it, write `payload` to its stdin, and read what it says.
pub async fn run(
    cli: &CliConfig,
    args: &[String],
    payload: &str,
    timeout: Duration,
) -> Result<Completed, ProcessError> {
    let mut child =
        spawn(&mut build(cli, args)?)
            .await
            .map_err(|source| ProcessError::CouldNotStart {
                command: cli.command.clone(),
                source,
            })?;

    if let Some(mut stdin) = child.stdin.take() {
        // A program that stops reading early — it has what it needs, or it
        // is about to fail — closes the pipe. That is EPIPE here, and not
        // an error: let the exit status and stdout speak instead.
        let _ = stdin.write_all(payload.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(source)) => {
            return Err(ProcessError::Failed {
                command: cli.command.clone(),
                source,
            });
        }
        // `kill_on_drop` kills the child as `child` is dropped on the way
        // out, so a wedged program does not outlive the call.
        Err(_) => {
            return Err(ProcessError::TimedOut {
                command: cli.command.clone(),
                after: timeout,
            });
        }
    };

    if output.stdout.len() > cli.max_output_bytes {
        return Err(ProcessError::TooMuchOutput {
            command: cli.command.clone(),
            bytes: output.stdout.len(),
            cap: cli.max_output_bytes,
        });
    }

    Ok(Completed {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        success: output.status.success(),
        code: output.status.code(),
    })
}
