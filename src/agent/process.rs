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

/// The most kept of one line an agent prints: far more than a line of its
/// JSON has cause to be. Whatever sends more without ending the line is
/// not sending lines, and is not held in memory while it does.
const LINE_BYTES: usize = 64 * 1024 * 1024;

/// The most kept of one line of an agent's error output.
const ERROR_LINE_BYTES: usize = 16 * 1024;

/// What comes out of a running agent.
pub enum Output {
    Line(String),
    /// It exited, with `code` unless a signal ended it; `errors` is the
    /// end of what it wrote to its error output.
    Exited {
        success: bool,
        code: Option<i32>,
        errors: String,
    },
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
    errors: Arc<Mutex<VecDeque<String>>>,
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
            // The threads the app does its waiting on hold most signals
            // off, and a program started from one inherits that: asked to
            // stop, it would never hear, and nor would anything it starts.
            unsafe {
                command.pre_exec(|| {
                    let mut none: libc::sigset_t = std::mem::zeroed();
                    libc::sigemptyset(&mut none);
                    libc::pthread_sigmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
                    Ok(())
                });
            }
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
                let mut reader = BufReader::new(stderr);
                let mut line = Vec::new();
                loop {
                    line.clear();
                    // A longer line is kept as far as it goes.
                    match read_line(&mut reader, &mut line, ERROR_LINE_BYTES) {
                        Ok((0, _)) | Err(_) => break,
                        Ok(_) => {}
                    }
                    let text = String::from_utf8_lossy(&line).trim_end().to_string();
                    let mut errors = errors.lock().unwrap_or_else(|e| e.into_inner());
                    if errors.len() == ERROR_LINES {
                        errors.pop_front();
                    }
                    errors.push_back(text);
                }
            });
        }
        let input = writer(stdin);
        let reader_exited = exited.clone();
        let reader_errors = errors.clone();
        std::thread::spawn(move || read(child, stdout, reader_errors, sender, reader_exited));
        let process = Process {
            input,
            pid,
            exited,
            errors,
        };
        Ok((process, receiver))
    }

    /// Sends one line to the agent.
    pub fn send(&self, line: String) {
        let _ = self.input.send(line);
    }

    /// Its process id.
    #[cfg(all(test, unix))]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Forgets what it has written to its error output so far: what came
    /// before the agent itself was running says nothing of why it stopped.
    pub fn forget_errors(&self) {
        self.errors.lock().unwrap_or_else(|e| e.into_inner()).clear();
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
            match read_line(&mut reader, &mut line, LINE_BYTES) {
                Ok((0, _)) | Err(_) => break,
                // Cut short, it is no longer what was sent: passed over.
                Ok((_, true)) => continue,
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
        success: status.as_ref().is_ok_and(|status| status.success()),
        code: status.ok().and_then(|status| status.code()),
        errors: errors.iter().cloned().collect::<Vec<_>>().join("\n"),
    });
}

/// Reads up to the next line break into `line`, without the break, keeping
/// no more than `most` bytes of it and passing over the rest. Gives how
/// many bytes were read, none at the end of the input, and whether the
/// line was cut short.
fn read_line(reader: &mut impl BufRead, line: &mut Vec<u8>, most: usize) -> std::io::Result<(usize, bool)> {
    let mut read = 0;
    let mut cut = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            return Ok((read, cut));
        }
        let (taken, ended) = match available.iter().position(|&byte| byte == b'\n') {
            Some(at) => (at + 1, true),
            None => (available.len(), false),
        };
        let content = if ended { taken - 1 } else { taken };
        let kept = content.min(most.saturating_sub(line.len()));
        line.extend_from_slice(&available[..kept]);
        cut |= kept < content;
        reader.consume(taken);
        read += taken;
        if ended {
            return Ok((read, cut));
        }
    }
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
    fn no_more_of_a_line_is_kept_than_is_allowed() {
        let long = "x".repeat(5000);
        let text = format!("short\n{long}\n\nlast, with no break");
        // Read a little at a time, as from a pipe.
        let mut reader = BufReader::with_capacity(7, text.as_bytes());
        let mut lines = Vec::new();
        let mut line = Vec::new();
        loop {
            line.clear();
            let (read, cut) = read_line(&mut reader, &mut line, 12).unwrap();
            if read == 0 {
                break;
            }
            lines.push((String::from_utf8(line.clone()).unwrap(), read, cut));
        }
        assert_eq!(
            lines,
            [
                ("short".to_string(), 6, false),
                // The rest of it was read past, not kept.
                ("x".repeat(12), 5001, true),
                (String::new(), 1, false),
                ("last, with n".to_string(), 19, true),
            ]
        );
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
                    Output::Exited { success, code, errors } => {
                        seen.push(format!("exit {success} {code:?} {errors}"));
                        break;
                    }
                }
            }
        });
        assert_eq!(seen, ["got hello", "exit false Some(3) oops"]);
    }

    /// What `script` prints and how it ends, run under `/bin/sh`.
    #[cfg(unix)]
    fn run(script: &str) -> Vec<String> {
        let launch = Launch {
            program: PathBuf::from("/bin/sh"),
            env: Vec::new(),
        };
        let args = vec!["-c".to_string(), script.to_string()];
        let (_process, mut receiver) = Process::spawn(&launch, &args, Path::new("/")).unwrap();
        let mut seen = Vec::new();
        futures::executor::block_on(async {
            use futures::StreamExt as _;
            while let Some(output) = receiver.next().await {
                match output {
                    Output::Line(line) => seen.push(line),
                    Output::Exited { code, .. } => {
                        seen.push(format!("exit {code:?}"));
                        break;
                    }
                }
            }
        });
        seen
    }

    #[cfg(unix)]
    #[test]
    fn a_program_started_from_a_thread_that_holds_signals_off_still_hears_them() {
        // As the app's background threads do.
        let seen = std::thread::spawn(|| {
            unsafe {
                let mut held: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut held);
                libc::sigaddset(&mut held, libc::SIGTERM);
                libc::sigaddset(&mut held, libc::SIGINT);
                libc::pthread_sigmask(libc::SIG_BLOCK, &held, std::ptr::null_mut());
            }
            run("kill -TERM $$; sleep 1; echo deaf")
        })
        .join()
        .unwrap();
        // Ended by the signal, rather than carrying on past it.
        assert_eq!(seen, ["exit None"]);
    }
}
