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
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quarry_core::{CliConfig, DockerConfig, NEVER_PASS_ENV};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::task::JoinHandle;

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
        match start(command) {
            Err(e) if e.raw_os_error() == Some(TEXT_FILE_BUSY) => {
                tokio::time::sleep(wait).await;
                wait *= 2;
            }
            started => return started,
        }
    }
    start(command)
}

/// One spawn in this process at a time.
///
/// Creating a pipe and marking it close-on-exec is two steps on macOS, and
/// a `fork` in another thread landing between them leaves the new child
/// holding a copy of a pipe that is none of its business. Whichever
/// descriptor it caught, the owner pays for it: a stdin we have closed
/// still has a writer, so the program waits for an EOF that never comes
/// and is reported as having timed out; a stdout we are reading still has
/// a writer, so EOF never ends the read; the script we have just written
/// is still open for writing, so the exec is refused with `ETXTBSY`. All
/// three were seen in CI and in test runs on a developer's machine.
///
/// Serialising the spawns removes the window rather than coping with what
/// comes out of it, and every subprocess this workspace starts comes
/// through here. A spawn does not wait for the program it starts, so the
/// lock is held for the length of a `fork` and an `exec`.
fn start(command: &mut Command) -> std::io::Result<tokio::process::Child> {
    let _one_at_a_time = SPAWNING.lock().unwrap_or_else(|held| held.into_inner());
    command.spawn()
}

static SPAWNING: Mutex<()> = Mutex::new(());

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

    // Drained as it arrives, each stream in a task of its own. A program
    // that fills the pipe buffer blocks on its own write until someone
    // reads, so collecting only after it exits would be a deadlock for any
    // program that prints more than a pipe holds.
    let stdout = Arc::new(Mutex::new(Vec::new()));
    let stderr = Arc::new(Mutex::new(Vec::new()));
    let mut readers = Vec::new();
    if let Some(pipe) = child.stdout.take() {
        readers.push(tokio::spawn(drain(pipe, Arc::clone(&stdout))));
    }
    if let Some(pipe) = child.stderr.take() {
        readers.push(tokio::spawn(drain(pipe, Arc::clone(&stderr))));
    }

    // Waiting on the program, not on EOF. EOF needs every writer to be
    // closed, and a program may leave a child of its own holding the write
    // end — or another thread's spawn may have leaked this pipe into an
    // unrelated child — so EOF can be arbitrarily later than the answer,
    // or never come. The exit is what says the program has finished.
    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(s)) => s,
        Ok(Err(source)) => {
            stop(readers);
            return Err(ProcessError::Failed {
                command: cli.command.clone(),
                source,
            });
        }
        // `kill_on_drop` kills the child as `child` is dropped on the way
        // out, so a wedged program does not outlive the call.
        Err(_) => {
            stop(readers);
            return Err(ProcessError::TimedOut {
                command: cli.command.clone(),
                after: timeout,
            });
        }
    };

    // It has exited, so everything it wrote is already in the pipe and one
    // more read collects it. Anything that has not arrived within this
    // window is being held by something that is not the program, and is
    // not worth hanging the answer on.
    for mut reader in readers {
        if tokio::time::timeout(AFTER_EXIT, &mut reader).await.is_err() {
            reader.abort();
        }
    }

    let stdout = take(&stdout);
    let stderr = take(&stderr);

    if stdout.len() > cli.max_output_bytes {
        return Err(ProcessError::TooMuchOutput {
            command: cli.command.clone(),
            bytes: stdout.len(),
            cap: cli.max_output_bytes,
        });
    }

    Ok(Completed {
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        success: status.success(),
        code: status.code(),
    })
}

/// How long output may still be arriving after the program has exited.
const AFTER_EXIT: Duration = Duration::from_millis(200);

/// Read one stream into `into` until it ends.
///
/// Appending as it goes, rather than returning at the end, is what lets a
/// reader be given up on without losing what it had already collected.
async fn drain<R: AsyncRead + Unpin>(mut pipe: R, into: Arc<Mutex<Vec<u8>>>) {
    let mut buf = [0u8; 8192];
    loop {
        match pipe.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => match into.lock() {
                Ok(mut held) => held.extend_from_slice(&buf[..n]),
                Err(_) => return,
            },
        }
    }
}

/// Give up on the readers, so a pipe nobody will close does not leave a
/// task behind for the rest of the process's life.
fn stop(readers: Vec<JoinHandle<()>>) {
    for reader in readers {
        reader.abort();
    }
}

/// What a reader collected, whether or not it was allowed to finish.
fn take(buf: &Arc<Mutex<Vec<u8>>>) -> Vec<u8> {
    match buf.lock() {
        Ok(mut held) => std::mem::take(&mut held),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}
