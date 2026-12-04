//! Running an agent CLI on pipes: finding it the way a terminal would,
//! reading what it prints line by line, and stopping it.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};

/// How many of the last lines an agent wrote to its error output are kept,
/// to say why it stopped.
const ERROR_LINES: usize = 20;

/// What comes out of a running agent.
pub enum Output {
    Line(String),
    /// It exited; `errors` is the end of what it wrote to its error output.
    Exited { success: bool, errors: String },
}

/// The environment terminals get from the person's login shell. Found once,
/// the first time an agent starts; `None` where there is no such shell.
pub fn login_environment() -> Option<&'static [(OsString, OsString)]> {
    static FOUND: OnceLock<Option<Vec<(OsString, OsString)>>> = OnceLock::new();
    FOUND.get_or_init(read_login_environment).as_deref()
}

#[cfg(not(unix))]
fn read_login_environment() -> Option<Vec<(OsString, OsString)>> {
    None
}

/// Asks the person's shell, started the way a terminal starts it, for its
/// environment.
#[cfg(unix)]
fn read_login_environment() -> Option<Vec<(OsString, OsString)>> {
    use std::io::Read as _;
    use std::os::unix::process::CommandExt as _;

    const MARK: &str = "__NEXUS_ENVIRONMENT__";
    let mut command = std::process::Command::new(crate::terminal::shell::program());
    command
        .args([
            "-l",
            "-i",
            "-c",
            &format!("printf '\\0{MARK}\\0'; /usr/bin/env -0"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // An interactive shell would otherwise fight over the terminal the app
    // was started from, if there is one.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let (sender, receiver) = mpsc::channel();
    // The shell is left to finish in its own time even if it is slow:
    // stopping one halfway through starting up can leave its locks behind.
    std::thread::spawn(move || {
        let mut output = Vec::new();
        let _ = stdout.read_to_end(&mut output);
        let _ = child.wait();
        let _ = sender.send(output);
    });
    let output = receiver.recv_timeout(Duration::from_secs(20)).ok()?;
    parse_environment(&output, MARK)
}

/// Reads `env -0` output that follows `\0MARK\0`, after whatever the
/// shell printed while starting.
#[cfg(unix)]
fn parse_environment(output: &[u8], mark: &str) -> Option<Vec<(OsString, OsString)>> {
    use std::os::unix::ffi::OsStringExt as _;

    let marker = format!("\0{mark}\0");
    let start = output
        .windows(marker.len())
        .rposition(|window| window == marker.as_bytes())?
        + marker.len();
    let variables: Vec<(OsString, OsString)> = output[start..]
        .split(|&byte| byte == 0)
        .filter_map(|entry| {
            let equals = entry.iter().position(|&byte| byte == b'=')?;
            let (name, value) = (&entry[..equals], &entry[equals + 1..]);
            (!name.is_empty()).then(|| {
                (
                    OsString::from_vec(name.to_vec()),
                    OsString::from_vec(value.to_vec()),
                )
            })
        })
        .collect();
    (!variables.is_empty()).then_some(variables)
}

/// Whether a variable from the shell is about the shell itself, or would
/// make the agent think it runs inside another agent.
fn left_out(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    name.starts_with("CLAUDE")
        || matches!(
            name.as_ref(),
            "PWD" | "OLDPWD" | "SHLVL" | "_" | "TERM" | "TERM_PROGRAM" | "COLORTERM"
        )
}

/// A program to run and the environment to run it in.
#[derive(Clone)]
pub struct Launch {
    pub program: PathBuf,
    /// Variables to set on top of the app's own.
    pub env: Vec<(OsString, OsString)>,
}

/// Finds `name` on the `PATH` a terminal would have. Blocking: the first
/// call asks the login shell.
pub fn locate(name: &str) -> Option<Launch> {
    let shell = login_environment();
    let env: Vec<(OsString, OsString)> = shell
        .map(|variables| {
            variables
                .iter()
                .filter(|(name, _)| !left_out(name))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let shell_path = env
        .iter()
        .find(|(variable, _)| variable == "PATH")
        .map(|(_, value)| value.clone());
    let program = shell_path
        .as_deref()
        .and_then(|path| on_path(name, path))
        .or_else(|| std::env::var_os("PATH").and_then(|path| on_path(name, &path)))?;
    Some(Launch { program, env })
}

/// The first `name` program in the folders of `path`.
pub fn on_path(name: &str, path: &OsStr) -> Option<PathBuf> {
    let names: Vec<String> = if cfg!(windows) {
        ["exe", "cmd", "bat"]
            .iter()
            .map(|extension| format!("{name}.{extension}"))
            .collect()
    } else {
        vec![name.to_string()]
    };
    std::env::split_paths(path)
        .flat_map(|folder| names.iter().map(move |name| folder.join(name)))
        .find(|program| program.is_file())
}

/// A running agent. Dropping it stops the agent.
pub struct Process {
    input: mpsc::Sender<String>,
    pid: u32,
    exited: Arc<AtomicBool>,
}

impl Process {
    /// Starts `launch` with `args` in `cwd`. What it prints arrives on the
    /// returned channel, line by line, then once that it exited.
    pub fn spawn(
        launch: &Launch,
        args: &[String],
        cwd: &Path,
    ) -> std::io::Result<(Process, UnboundedReceiver<Output>)> {
        let mut command = crate::platform::command(&launch.program);
        command
            .args(args)
            .current_dir(cwd)
            .envs(launch.env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            // A group of its own, so stopping it stops what it started too.
            command.process_group(0);
        }
        let mut child = command.spawn()?;
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (sender, receiver) = unbounded();
        let exited = Arc::new(AtomicBool::new(false));
        let errors = Arc::new(Mutex::new(VecDeque::new()));

        if let Some(stderr) = stderr {
            let errors = errors.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines() {
                    let Ok(line) = line else { break };
                    let mut errors = errors.lock().unwrap_or_else(|e| e.into_inner());
                    if errors.len() == ERROR_LINES {
                        errors.pop_front();
                    }
                    errors.push_back(line);
                }
            });
        }
        let input = writer(stdin);
        let reader_exited = exited.clone();
        std::thread::spawn(move || read(child, stdout, errors, sender, reader_exited));
        Ok((Process { input, pid, exited }, receiver))
    }

    /// Sends one line to the agent.
    pub fn send(&self, line: String) {
        let _ = self.input.send(line);
    }
}

/// Writes lines to the agent on a thread of its own, so a full pipe never
/// holds up the app.
fn writer(stdin: Option<ChildStdin>) -> mpsc::Sender<String> {
    let (sender, receiver) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let Some(mut stdin) = stdin else { return };
        for mut line in receiver {
            line.push('\n');
            if stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()).is_err() {
                break;
            }
        }
    });
    sender
}

fn read(
    mut child: Child,
    stdout: Option<std::process::ChildStdout>,
    errors: Arc<Mutex<VecDeque<String>>>,
    sender: UnboundedSender<Output>,
    exited: Arc<AtomicBool>,
) {
    if let Some(stdout) = stdout {
        let mut reader = BufReader::new(stdout);
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&line).trim_end().to_string();
                    if !text.is_empty() && sender.unbounded_send(Output::Line(text)).is_err() {
                        // Nobody is listening any more; keep draining so the
                        // agent is not stuck on a full pipe while it exits.
                        continue;
                    }
                }
            }
        }
    }
    let status = child.wait();
    exited.store(true, Ordering::SeqCst);
    // Give the error reader a moment to take in the last of it.
    std::thread::sleep(Duration::from_millis(50));
    let errors = errors.lock().unwrap_or_else(|e| e.into_inner());
    let _ = sender.unbounded_send(Output::Exited {
        success: status.is_ok_and(|status| status.success()),
        errors: errors.iter().cloned().collect::<Vec<_>>().join("\n"),
    });
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.exited.load(Ordering::SeqCst) {
            return;
        }
        let pid = self.pid;
        let exited = self.exited.clone();
        // Asked to stop first, so it can finish writing its chat log; made
        // to stop if it has not after a while.
        terminate(pid, false);
        std::thread::spawn(move || {
            for _ in 0..30 {
                std::thread::sleep(Duration::from_millis(100));
                if exited.load(Ordering::SeqCst) {
                    return;
                }
            }
            terminate(pid, true);
        });
    }
}

#[cfg(unix)]
fn terminate(pid: u32, force: bool) {
    let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
    unsafe {
        libc::kill(-(pid as libc::pid_t), signal);
    }
}

#[cfg(windows)]
fn terminate(pid: u32, _force: bool) {
    let _ = crate::platform::command("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_environment_is_read_past_what_the_shell_printed() {
        let output = b"Welcome!\n\0__M__\0PATH=/opt/bin:/usr/bin\0EDITOR=vim\0MULTI=a\nb\0";
        let env = parse_environment(output, "__M__").unwrap();
        assert_eq!(
            env,
            [
                ("PATH".into(), "/opt/bin:/usr/bin".into()),
                ("EDITOR".into(), "vim".into()),
                ("MULTI".into(), "a\nb".into()),
            ]
        );
        assert_eq!(parse_environment(b"PATH=/bin\0", "__M__"), None);
    }

    #[test]
    fn shell_and_agent_variables_are_left_out() {
        assert!(left_out(OsStr::new("CLAUDECODE")));
        assert!(left_out(OsStr::new("SHLVL")));
        assert!(!left_out(OsStr::new("PATH")));
        assert!(!left_out(OsStr::new("ANTHROPIC_API_KEY")));
    }

    #[cfg(unix)]
    #[test]
    fn lines_come_through_and_then_the_exit() {
        let launch = Launch {
            program: PathBuf::from("/bin/sh"),
            env: Vec::new(),
        };
        let args = vec!["-c".to_string(), "read x; echo got $x; echo oops >&2; exit 3".to_string()];
        let (process, mut receiver) = Process::spawn(&launch, &args, Path::new("/")).unwrap();
        process.send("hello".into());
        let mut seen = Vec::new();
        futures::executor::block_on(async {
            use futures::StreamExt as _;
            while let Some(output) = receiver.next().await {
                match output {
                    Output::Line(line) => seen.push(line),
                    Output::Exited { success, errors } => {
                        seen.push(format!("exit {success} {errors}"));
                        break;
                    }
                }
            }
        });
        assert_eq!(seen, ["got hello", "exit false oops"]);
    }
}
