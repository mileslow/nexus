//! Asking GPT-6-Luna something through a one-off Codex agent (`codex exec`).
//!
//! The chat search and the tab summaries both work this way. The agent runs
//! read-only in a folder of its own, leaves no chat of its own behind, and
//! answers in a fixed shape that it writes to a file.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::agent::process::on_path;
use crate::chat_search::push_capped;
use crate::platform;

/// The model the agents run.
const MODEL: &str = "gpt-6-luna";
/// What to call that model on screen.
pub const MODEL_NAME: &str = "GPT-6-Luna";

const SCHEMA_FILE: &str = "schema.json";
const ANSWER_FILE: &str = "answer.json";
const ERRORS_FILE: &str = "errors.txt";
const RUN_PREFIX: &str = "run-";

/// Lets a running agent be stopped from another thread.
#[derive(Default)]
pub struct Handle {
    cancelled: AtomicBool,
    /// The agent's process id, from when it starts until it is reaped.
    process: Mutex<Option<u32>>,
}

impl Handle {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        // Reaping happens under this lock, so the id still names the agent.
        if let Some(pid) = *self.process.lock().unwrap_or_else(|e| e.into_inner()) {
            kill_tree(pid);
        }
    }

    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

#[cfg(unix)]
fn kill_tree(pid: u32) {
    // The agent runs in a process group of its own.
    unsafe {
        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
    }
}

#[cfg(windows)]
fn kill_tree(pid: u32) {
    let _ = platform::command("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

// ---------------------------------------------------------------------------
// The folder an agent runs in
// ---------------------------------------------------------------------------

/// A folder of its own for one agent, removed when it is dropped.
pub struct RunDir(PathBuf);

impl RunDir {
    /// Makes a new, empty folder under `base`, first clearing out any that
    /// earlier runs never got to tidy up.
    pub fn new(base: &Path) -> io::Result<Self> {
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        remove_old_runs(base);
        let dir = base.join(format!(
            "{RUN_PREFIX}{}-{}",
            std::process::id(),
            RUNS.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for RunDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn remove_old_runs(base: &Path) {
    const OLD: Duration = Duration::from_secs(24 * 60 * 60);
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > OLD));
        if old && entry.file_name().to_string_lossy().starts_with(RUN_PREFIX) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

// ---------------------------------------------------------------------------
// Running Codex
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Codex {
    program: PathBuf,
    /// The `PATH` to run it with, when the app's own doesn't reach it.
    path: Option<OsString>,
}

/// The Codex CLI, or why it can't be used.
pub fn find() -> Result<Codex, String> {
    static FOUND: Mutex<Option<Codex>> = Mutex::new(None);
    let mut found = FOUND.lock().unwrap_or_else(|e| e.into_inner());
    if found.as_ref().is_none_or(|codex| !codex.program.is_file()) {
        *found = locate();
    }
    found
        .clone()
        .ok_or_else(|| "Codex isn't installed, or isn't on your PATH. Install the Codex CLI and try again.".into())
}

fn locate() -> Option<Codex> {
    if let Some(program) = std::env::var_os("PATH").and_then(|path| on_path("codex", &path)) {
        return Some(Codex {
            program,
            path: None,
        });
    }
    // An app opened from the Finder gets a bare PATH; the person's shell
    // knows the real one, which Codex also needs to find `node`.
    let path = login_shell_path()?;
    let program = on_path("codex", &path)?;
    Some(Codex {
        program,
        path: Some(path),
    })
}

/// The `PATH` the person's shell sets up for a terminal.
fn login_shell_path() -> Option<OsString> {
    crate::agent::process::login_environment()?
        .iter()
        .find(|(name, _)| name == "PATH")
        .map(|(_, value)| value.clone())
        .filter(|path| !path.is_empty())
}

/// What to ask the agent.
pub struct Question<'a> {
    pub prompt: &'a str,
    /// The JSON schema the answer must follow.
    pub schema: &'a str,
    /// How hard the model thinks: `low`, `medium` or `high`.
    pub effort: &'a str,
    /// An agent that runs longer than this is stuck, and is stopped.
    pub time_limit: Duration,
}

/// Runs the agent in `dir`, waits for it to finish and returns its answer.
/// Blocking: run it on a background thread.
pub fn ask(codex: &Codex, dir: &Path, question: Question, handle: &Handle) -> Result<String, String> {
    let failed = |error: io::Error| format!("Couldn't start Codex: {error}");
    fs::write(dir.join(SCHEMA_FILE), question.schema).map_err(failed)?;
    let errors = File::create(dir.join(ERRORS_FILE)).map_err(failed)?;

    let mut command = platform::command(&codex.program);
    command
        .args([
            "exec",
            // None of the person's MCP servers or hooks are needed.
            "--ignore-user-config",
            "-m",
            MODEL,
            "-c",
            &format!("model_reasoning_effort={}", question.effort),
            "-s",
            "read-only",
            "--skip-git-repo-check",
            // The agent's own work is not a chat worth keeping.
            "--ephemeral",
            "--color",
            "never",
            "--output-schema",
            SCHEMA_FILE,
            "-o",
            ANSWER_FILE,
            "-",
        ])
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(errors);
    if let Some(path) = &codex.path {
        command.env("PATH", path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // A group of its own, so stopping it stops what it started too.
        command.process_group(0);
    }

    let mut child = {
        let mut process = handle.process.lock().unwrap_or_else(|e| e.into_inner());
        if handle.cancelled() {
            return Err("Cancelled".into());
        }
        let child = command.spawn().map_err(failed)?;
        *process = Some(child.id());
        child
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(question.prompt.as_bytes());
    }

    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if started.elapsed() > question.time_limit && !timed_out {
            timed_out = true;
            kill_tree(child.id());
        }
        {
            let mut process = handle.process.lock().unwrap_or_else(|e| e.into_inner());
            match child.try_wait() {
                Ok(None) => {}
                finished => {
                    *process = None;
                    break finished;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    };

    if handle.cancelled() {
        return Err("Cancelled".into());
    }
    if timed_out {
        return Err("Codex took too long and was stopped".into());
    }
    match status {
        Ok(Some(status)) if status.success() => {
            Ok(fs::read_to_string(dir.join(ANSWER_FILE)).unwrap_or_default())
        }
        _ => Err(failure(
            &fs::read_to_string(dir.join(ERRORS_FILE)).unwrap_or_default(),
        )),
    }
}

/// Says why Codex failed, from what it printed on the way out.
fn failure(errors: &str) -> String {
    let last = errors
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let last = last.strip_prefix("ERROR:").unwrap_or(last).trim();
    if last.contains("401") || last.to_lowercase().contains("not logged in") {
        return "Codex isn't signed in. Run `codex login` in a terminal, then try again.".into();
    }
    if last.is_empty() {
        return "Codex stopped without an answer".into();
    }
    let mut message = String::from("Codex failed: ");
    push_capped(&mut message, last, 200);
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_are_explained() {
        assert_eq!(
            failure("user\nhi\n\nERROR: The 'x' model is not supported.\n"),
            "Codex failed: The 'x' model is not supported."
        );
        assert!(failure("ERROR: unexpected status 401 Unauthorized: Missing bearer\n")
            .contains("codex login"));
        assert_eq!(failure("\n"), "Codex stopped without an answer");
    }

    #[test]
    fn run_folders_are_new_and_removed() {
        let base = std::env::temp_dir().join(format!("nexus-codex-exec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let first = RunDir::new(&base).unwrap();
        let second = RunDir::new(&base).unwrap();
        assert_ne!(first.path(), second.path());
        assert!(first.path().is_dir());
        let path = first.path().to_path_buf();
        drop(first);
        assert!(!path.exists());
        drop(second);
        let _ = fs::remove_dir_all(&base);
    }
}
