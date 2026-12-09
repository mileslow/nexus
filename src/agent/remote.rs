//! An agent run on another machine: started there over `ssh`, with its
//! JSON lines carried on the connection in place of a pipe on this one.
//!
//! `ssh` is asked for a plain `sh` on the machine and handed a short script
//! on its input, so nothing has to survive the quoting rules of whichever
//! shell the machine signs the person in to. The script takes on the
//! environment a terminal there has, goes to the chat's folder, says what
//! it found, and then becomes the agent, which reads the rest of the input.
//! Nothing is sent to the agent until the script says it is ready: a shell
//! reading its script from a pipe may take in more than the script.
//!
//! An agent on this machine ends with the pipes it talks on. One on another
//! machine would not: it has no terminal to be hung up with, so when the
//! connection goes it carries on with whatever it was running, with nobody
//! there to see it or stop it. The script leaves a watcher beside it that
//! stops it once the connection is gone, and a note of which process it
//! is, so the chat's next agent can stop one whose connection was lost
//! without that machine noticing.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures::channel::mpsc::{TryRecvError, UnboundedReceiver};

use super::process::{self, Output, Process};
use crate::ssh::SshTarget;
use crate::terminal::shell::{quote, Kind};

/// How long a machine has to get an agent ready before it is given up on.
const ARRIVE_TIMEOUT: Duration = Duration::from_secs(90);

/// The code `ssh` leaves with when it could not connect, or lost the
/// connection.
pub const SSH_FAILED: i32 = 255;

/// The most of a chat's log sent back to show its history.
const LOG_BYTES: u64 = super::claude::HISTORY_BYTES;

// What the script says on its way, each on a line of its own.
const HOME: &str = "__NEXUS_HOME__ ";
const DIR: &str = "__NEXUS_DIR__ ";
const NO_DIR: &str = "__NEXUS_NO_DIR__";
const MISSING: &str = "__NEXUS_MISSING__";
const LOG: &str = "__NEXUS_LOG__ ";
const LOG_END: &str = "__NEXUS_LOG_END__";
const READY: &str = "__NEXUS_READY__";

/// Gets ready to run `$nexus_program` in `$nexus_dir`. It runs with no
/// input, so nothing in it can take the lines meant for the agent.
///
/// The environment is the login shell's, started the way a terminal starts
/// it (where the person's PATH and keys are usually set), or as a plain
/// login shell if that says nothing. It is asked for rather than run
/// through, so whatever its startup files print or start cannot get in the
/// way. A few folders agents are installed to are looked in as well.
const SETUP: &str = r#"nexus_setup() {
    nexus_shell=${SHELL:-/bin/sh}
    nexus_env=
    for nexus_flags in '-l -i' '-l'; do
        nexus_env=$("$nexus_shell" $nexus_flags -c 'echo; echo __NEXUS_ENV__; env' 2>/dev/null) || true
        case $nexus_env in *__NEXUS_ENV__*) break ;; esac
        nexus_env=
    done
    nexus_seen=
    while IFS= read -r nexus_line; do
        if [ -z "$nexus_seen" ]; then
            if [ "$nexus_line" = __NEXUS_ENV__ ]; then nexus_seen=1; fi
            continue
        fi
        nexus_name=${nexus_line%%=*}
        case $nexus_name in
            "$nexus_line" | '' | [!A-Za-z_]* | *[!A-Za-z0-9_]*) continue ;;
            PWD | OLDPWD | SHLVL | _ | TERM | SHELLOPTS | BASHOPTS | PPID | UID | EUID | IFS | nexus_*) continue ;;
        esac
        command export "$nexus_name=${nexus_line#*=}" 2>/dev/null
    done <<NEXUS_ENV
$nexus_env
NEXUS_ENV
    for nexus_extra in "$HOME/.local/bin" "$HOME/.npm-global/bin" "$HOME/.bun/bin" /opt/homebrew/bin /usr/local/bin; do
        case ":$PATH:" in
            *":$nexus_extra:"*) ;;
            *) if [ -d "$nexus_extra" ]; then PATH="$PATH:$nexus_extra"; fi ;;
        esac
    done
    export PATH
    case $nexus_dir in
        '~') nexus_dir=$HOME ;;
        '~/'*) nexus_dir=$HOME/${nexus_dir#'~/'} ;;
    esac
    cd "$HOME" 2>/dev/null || cd /
    if [ -n "$nexus_dir" ] && ! cd "$nexus_dir" 2>/dev/null; then
        printf '%s\n' __NEXUS_NO_DIR__
    fi
    printf '%s\n' "__NEXUS_HOME__ $HOME" "__NEXUS_DIR__ $(pwd)"
    if ! command -v "$nexus_program" >/dev/null 2>&1; then
        printf '%s\n' __NEXUS_MISSING__
        return 1
    fi
    if [ -n "$nexus_chat" ]; then
        for nexus_log in "${CLAUDE_CONFIG_DIR:-$HOME/.claude}"/projects/*/"$nexus_chat".jsonl; do
            if [ -f "$nexus_log" ]; then
                printf '%s\n' "__NEXUS_LOG__ $(wc -c <"$nexus_log")"
                tail -c "$nexus_log_bytes" "$nexus_log"
                printf '\n%s\n' __NEXUS_LOG_END__
                break
            fi
        done
    fi
    nexus_note
    nexus_holder=
    nexus_up=$$
    while [ -n "$nexus_up" ] && [ "$nexus_up" -gt 1 ] 2>/dev/null; do
        nexus_up=$(ps -o ppid= -p "$nexus_up" 2>/dev/null | tr -d ' ')
        case $(ps -o comm= -p "$nexus_up" 2>/dev/null) in
            *sshd*) nexus_holder=$nexus_up; break ;;
        esac
    done
    nexus_group=$(ps -o pgid= -p $$ 2>/dev/null | tr -d ' ')
}
"#;

/// Notes which process the chat's agent is (this one, once it becomes the
/// agent), having first stopped the one noted before if that is still
/// running: its connection was lost without this machine noticing, and it
/// would go on working alongside the new one. A process is known by its
/// number and when it started, since numbers are used again.
///
/// The notes are kept in a folder only the person can write to, and a
/// process is signalled only while it is still the one noted, so a note
/// cannot be made to stop anything else.
const NOTE: &str = r#"nexus_started() {
    ps -o lstart= -p "$1" 2>/dev/null
}
nexus_same() {
    [ -n "$2" ] && [ "$(nexus_started "$1")" = "$2" ]
}
nexus_note() {
    nexus_mark=
    if [ -z "$nexus_key" ] || [ -z "$(nexus_started $$)" ]; then return 0; fi
    nexus_notes=${XDG_CACHE_HOME:-$HOME/.cache}/nexus/agents
    mkdir -p "$nexus_notes" 2>/dev/null || return 0
    if [ -L "$nexus_notes" ] || ! [ -O "$nexus_notes" ]; then return 0; fi
    chmod 700 "$nexus_notes" 2>/dev/null || return 0
    nexus_mark=$nexus_notes/$nexus_key
    nexus_old=
    nexus_old_born=
    if [ -f "$nexus_mark" ] && ! [ -L "$nexus_mark" ]; then
        nexus_old=$(sed -n 1p "$nexus_mark" 2>/dev/null)
        nexus_old_born=$(sed -n 2p "$nexus_mark" 2>/dev/null)
    fi
    case $nexus_old in
        '' | *[!0-9]* | 0 | 1 | "$$") ;;
        *)
            if nexus_same "$nexus_old" "$nexus_old_born"; then
                nexus_old_group=$(ps -o pgid= -p "$nexus_old" 2>/dev/null | tr -d ' ')
                case $nexus_old_group in
                    '' | *[!0-9]* | 0 | 1 | "$(ps -o pgid= -p $$ 2>/dev/null | tr -d ' ')") nexus_old_group= ;;
                esac
                # It and what it started are asked to stop while it is
                # known to be the one noted.
                if [ -n "$nexus_old_group" ]; then kill -TERM -- "-$nexus_old_group" 2>/dev/null; fi
                kill -TERM "$nexus_old" 2>/dev/null
                for nexus_wait in 1 2 3; do
                    nexus_same "$nexus_old" "$nexus_old_born" || break
                    sleep 1
                done
                if nexus_same "$nexus_old" "$nexus_old_born"; then
                    if [ -n "$nexus_old_group" ]; then kill -KILL -- "-$nexus_old_group" 2>/dev/null; fi
                    kill -KILL "$nexus_old" 2>/dev/null
                fi
            fi
            ;;
    esac
    rm -f "$nexus_mark" 2>/dev/null
    { printf '%s\n' "$$"; nexus_started $$; } >"$nexus_mark" 2>/dev/null || nexus_mark=
    return 0
}
"#;

/// Watches over the agent, process `$1`, from outside it. When what held
/// its connection (`$2`, the `sshd` that started it) is gone, the agent is
/// asked to stop, and then it and whatever it left running (its process
/// group, `$3`, which this is part of) are made to. When the agent ends,
/// its note is taken away. It holds none of the connection's pipes, which
/// would keep the connection open after the agent ended. The agent is
/// known by its number and when it started, as numbers are used again.
const WATCH: &str = r#"nexus_alive() {
    case $(ps -o stat= -p "$1" 2>/dev/null) in
        '' | Z*) return 1 ;;
    esac
    return 0
}
nexus_watch() {
    trap '' HUP INT TERM PIPE
    nexus_born=$(nexus_started "$1")
    nexus_lost=
    while nexus_same "$1" "$nexus_born"; do
        if [ -n "$2" ] && ! nexus_alive "$2"; then
            nexus_lost=1
            kill -TERM "$1" 2>/dev/null
            for nexus_wait in 1 2 3; do
                nexus_same "$1" "$nexus_born" || break
                sleep 1
            done
            break
        fi
        sleep 2
    done
    if [ -n "$nexus_mark" ] && [ "$(sed -n 1p "$nexus_mark" 2>/dev/null)" = "$1" ]; then
        rm -f "$nexus_mark"
    fi
    if [ -n "$nexus_lost" ]; then
        if nexus_same "$1" "$nexus_born"; then kill -KILL "$1" 2>/dev/null; fi
        # This is one of the group, so the group is still the agent's.
        case $3 in
            '' | *[!0-9]* | 0 | 1) ;;
            *) kill -KILL -- "-$3" 2>/dev/null ;;
        esac
    fi
}
"#;

/// What to run on the other machine.
pub struct Start<'a> {
    /// The agent's command, found on the machine's own PATH.
    pub program: &'a str,
    pub args: &'a [String],
    /// Variables to set for it, on top of the machine's own.
    pub env: &'a [(&'a str, &'a str)],
    /// The folder to run it in: one on that machine, or one under its home
    /// folder written `~/…`. Its home folder for none.
    pub dir: Option<&'a Path>,
    /// The Claude Code chat whose log is wanted back first.
    pub log_of: Option<&'a str>,
    /// A name of the chat's own, the same each time its agent is started,
    /// by which an agent of it left running there is found and stopped.
    /// Letters, digits and dashes only.
    pub key: Option<&'a str>,
}

/// What the machine said while getting the agent ready.
#[derive(Debug, Default, PartialEq)]
pub struct Arrival {
    /// The person's home folder there.
    pub home: Option<PathBuf>,
    /// The folder the agent runs in.
    pub dir: Option<PathBuf>,
    /// Whether the folder asked for could not be gone to, and the agent
    /// runs in the home folder instead.
    pub dir_missing: bool,
    /// The end of the chat's log, and whether its start was left off.
    pub log: Option<(String, bool)>,
}

/// Why an agent could not be started on the machine.
#[derive(Debug, PartialEq)]
pub enum Failure {
    /// `ssh` could not be run on this machine.
    NoSsh(String),
    /// `ssh` could not reach the machine or sign in to it; what it said.
    Unreachable(String),
    /// The agent's command is not installed there.
    Missing,
    /// The machine ended the connection before the agent started; what was
    /// said on the way.
    Stopped(String),
    /// Nothing came back in time.
    Silent,
}

impl Failure {
    /// The failure in words, for a chat of `label` (run as `program`) on
    /// `machine`.
    pub fn message(&self, label: &str, program: &str, machine: &str) -> String {
        match self {
            Failure::NoSsh(error) => format!("Couldn't run `ssh` on this machine: {error}"),
            Failure::Unreachable(said) => unreachable_message(machine, said),
            Failure::Missing => format!(
                "{label} isn't installed on {machine}, or isn't on its PATH. \
                 Install the `{program}` command there, then restart."
            ),
            Failure::Stopped(said) if said.is_empty() => {
                format!("{machine} closed the connection before {label} started.")
            }
            Failure::Stopped(said) => {
                format!("{machine} closed the connection before {label} started: {said}")
            }
            Failure::Silent => format!("{machine} didn't answer in time."),
        }
    }
}

/// Says that `machine` could not be reached, from what `ssh` said.
pub fn unreachable_message(machine: &str, said: &str) -> String {
    let lower = said.to_lowercase();
    // A chat's connection cannot be asked for a password, or to trust a key.
    let unanswerable = lower.contains("permission denied")
        || lower.contains("host key verification failed")
        || lower.contains("passphrase");
    let mut message = if said.is_empty() {
        format!("Couldn't connect to {machine}.")
    } else {
        format!("Couldn't connect to {machine}: {said}")
    };
    if unanswerable {
        message.push_str(
            " A chat can't answer what `ssh` asks: connect in a terminal here first, \
             and use a key that needs no password.",
        );
    }
    message
}

/// The last thing said in `errors` that says anything, without the codes
/// that color it in a terminal.
pub fn last_said(errors: &str) -> String {
    errors
        .lines()
        .rev()
        .map(|line| plain(line).trim().to_string())
        .find(|line| !line.is_empty())
        .unwrap_or_default()
}

/// `text` without a terminal's escape sequences.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        // A sequence runs from `ESC [` to its final letter; any other
        // escape is the one character after it.
        if chars.next_if_eq(&'[').is_some() {
            while chars.next().is_some_and(|c| !('\u{40}'..='\u{7e}').contains(&c)) {}
        } else {
            chars.next();
        }
    }
    out
}

/// Says that the connection to `machine` was lost while an agent ran
/// there. `errors` holds what the agent wrote as well as what `ssh` did:
/// only `ssh`'s own last words say anything about the connection.
pub fn lost_message(machine: &str, errors: &str) -> String {
    let said = last_said(errors);
    let lower = said.to_lowercase();
    let from_ssh = lower.starts_with("ssh:")
        || [
            "connection to",
            "connection closed",
            "connection reset",
            "connection timed out",
            "timeout, server",
            "broken pipe",
            "client_loop",
            "kex_exchange",
        ]
        .iter()
        .any(|sign| lower.contains(sign));
    if from_ssh {
        format!("The connection to {machine} was lost: {said}")
    } else {
        format!("The connection to {machine} was lost.")
    }
}

/// The words for `ssh` that open a connection to `target` for an agent to
/// talk over, running `sh` there.
///
/// An option given first is the one `ssh` keeps, so these hold whatever the
/// person's configuration says: no terminal and no command of the
/// configuration's own, which would garble the lines; no questions, which
/// nobody could answer; no forwarded ports, which a terminal's connection
/// already holds; no forwarded keys or display, which an agent left to
/// itself is not handed unless `-A` is typed with the machine; and a
/// connection that is given up on when it cannot be made or has gone
/// quiet, rather than waited on for good. It never becomes the connection
/// others are shared over, which would end with the chat. Where the
/// configuration has it share one that is already open, it does, as a
/// machine that asks for a password can be reached no other way; these
/// settings are then that connection's, and the agent ends when its input
/// closes rather than when the connection does.
pub fn ssh_args(target: &SshTarget) -> Vec<String> {
    let mut args: Vec<String> = [
        "RequestTTY=no",
        "RemoteCommand=none",
        "BatchMode=yes",
        "ClearAllForwardings=yes",
        "ForwardAgent=no",
        "ForwardX11=no",
        "ControlMaster=no",
        "ConnectTimeout=20",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=4",
        "LogLevel=ERROR",
    ]
    .iter()
    .flat_map(|option| ["-o".to_string(), option.to_string()])
    .collect();
    args.extend(target.connection_args());
    // After the person's own words, where a `-t` among them would win.
    args.push("-T".into());
    args.push("sh".into());
    args
}

/// The script `sh` on the machine is handed. Its last line says it is
/// ready and becomes the agent in one step, so the shell has read all of
/// the script before anything else is sent.
pub fn script(start: &Start) -> String {
    let word = |text: &str| quote(text, Kind::Posix);
    let dir = start.dir.map(|dir| dir.to_string_lossy()).unwrap_or_default();
    // Used as a file's name there.
    let key = start
        .key
        .filter(|key| !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or_default();
    let mut script = format!(
        "nexus_program={}\nnexus_dir={}\nnexus_chat={}\nnexus_key={}\nnexus_log_bytes={LOG_BYTES}\n\
         {NOTE}{WATCH}{SETUP}",
        word(start.program),
        word(&dir),
        word(start.log_of.unwrap_or_default()),
        word(key),
    );
    script.push_str("nexus_setup </dev/null || exit 127\n");
    // Left behind on its own, not as the agent's child.
    script.push_str(
        "if [ -n \"$nexus_holder$nexus_mark\" ]; then \
         (nexus_watch \"$$\" \"$nexus_holder\" \"$nexus_group\" </dev/null >/dev/null 2>&1 &); fi\n",
    );
    for (name, value) in start.env {
        script.push_str(&format!("export {name}={}\n", word(value)));
    }
    script.push_str(&format!("printf '%s\\n' {READY} && exec \"$nexus_program\""));
    for arg in start.args {
        script.push(' ');
        script.push_str(&word(arg));
    }
    script
}

/// Starts an agent on `target`, and waits until it is running there.
/// Blocking: it takes as long as connecting does.
pub fn start(
    target: &SshTarget,
    start: &Start,
) -> Result<(Process, UnboundedReceiver<Output>, Arrival), Failure> {
    let launch = process::locate("ssh").ok_or_else(|| {
        Failure::NoSsh("it isn't installed, or isn't on your PATH.".to_string())
    })?;
    let cwd = crate::platform::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    let (process, mut receiver) = Process::spawn(&launch, &ssh_args(target), &cwd)
        .map_err(|error| Failure::NoSsh(error.to_string()))?;
    process.send(script(start));
    let arrival = arrive(&mut receiver, ARRIVE_TIMEOUT)?;
    // Whatever was said on the way was not about the agent.
    process.forget_errors();
    Ok((process, receiver, arrival))
}

/// Reads what the script says until the agent is ready.
fn arrive(receiver: &mut UnboundedReceiver<Output>, timeout: Duration) -> Result<Arrival, Failure> {
    let mut arrival = Arrival::default();
    let mut missing = false;
    // The log being sent back, and how long the whole of it is.
    let mut log: Option<(String, u64)> = None;
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let line = match receiver.try_recv() {
            Ok(Output::Line(line)) => line,
            Ok(Output::Exited { code, errors, .. }) => {
                let said = last_said(&errors);
                return Err(if missing {
                    Failure::Missing
                } else if code == Some(SSH_FAILED) {
                    Failure::Unreachable(said)
                } else {
                    Failure::Stopped(said)
                });
            }
            Err(TryRecvError::Closed) => return Err(Failure::Stopped(String::new())),
            Err(TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
        };
        if let Some((text, size)) = &mut log {
            if line == LOG_END {
                arrival.log = Some((std::mem::take(text), *size > LOG_BYTES));
                log = None;
            } else if text.len() as u64 <= LOG_BYTES {
                // No more is kept than was asked for, whatever is sent.
                text.push_str(&line);
                text.push('\n');
            } else {
                *size = u64::MAX;
            }
        } else if line == READY {
            return Ok(arrival);
        } else if line == MISSING {
            missing = true;
        } else if line == NO_DIR {
            arrival.dir_missing = true;
        } else if let Some(home) = line.strip_prefix(HOME) {
            arrival.home = Some(PathBuf::from(home));
        } else if let Some(dir) = line.strip_prefix(DIR) {
            arrival.dir = Some(PathBuf::from(dir));
        } else if let Some(size) = line.strip_prefix(LOG) {
            log = Some((String::new(), size.trim().parse().unwrap_or(0)));
        }
        // Anything else is the machine's own chatter on the way in.
    }
    Err(Failure::Silent)
}

/// A folder on another machine as it is shown: `~` for the home folder
/// there, and `~/…` for what is under it.
pub fn display_dir(dir: &Path, home: Option<&Path>) -> String {
    let text = dir.to_string_lossy();
    let Some(home) = home.map(|home| home.to_string_lossy()).filter(|home| home.len() > 1) else {
        return text.into_owned();
    };
    match text.strip_prefix(home.as_ref()) {
        Some("") => "~".to_string(),
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => text.into_owned(),
    }
}

/// The folder `typed` names on another machine, for a chat now in `dir`
/// there: one written from the root or from `~` as it is, anything else
/// from `dir`.
pub fn folder_named(typed: &str, dir: &Path) -> PathBuf {
    let typed = typed.trim();
    if typed.starts_with('/') || typed == "~" || typed.starts_with("~/") || dir.as_os_str().is_empty() {
        return PathBuf::from(typed);
    }
    PathBuf::from(format!("{}/{typed}", dir.to_string_lossy().trim_end_matches('/')))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::agent::process::Launch;

    /// A scratch folder to stand for the other machine's home folder.
    struct Machine {
        home: PathBuf,
    }

    impl Machine {
        fn new(name: &str) -> Self {
            let home = std::env::temp_dir().join(format!("nexus-remote-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(home.join("bin")).unwrap();
            std::fs::create_dir_all(home.join("code/app")).unwrap();
            // Resolved, as the shell there reports it.
            let home = home.canonicalize().unwrap();
            // Stands in for an agent: says where it runs and what it was
            // given, then repeats what it is sent.
            let agent = home.join("bin/agent");
            std::fs::write(
                &agent,
                "#!/bin/sh\necho \"in $(pwd) with $* and $NEXUS_TEST\"\nexec cat\n",
            )
            .unwrap();
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
            Machine { home }
        }

        /// Runs the script the way the machine would, without `ssh`: a
        /// plain `sh` handed it on its input.
        fn run(&self, start: &Start) -> (Process, UnboundedReceiver<Output>, Result<Arrival, Failure>) {
            let launch = Launch {
                program: PathBuf::from("/bin/sh"),
                env: vec![
                    ("HOME".into(), self.home.clone().into()),
                    // No startup files of the person running the tests.
                    ("SHELL".into(), "/bin/sh".into()),
                    ("ENV".into(), "".into()),
                    ("PATH".into(), format!("{}/bin:/usr/bin:/bin", self.home.display()).into()),
                    ("CLAUDE_CONFIG_DIR".into(), self.home.join(".claude").into()),
                    ("XDG_CACHE_HOME".into(), self.home.join(".cache").into()),
                ],
            };
            // Under a process named as the `sshd` that holds a connection
            // is, which outlives the shell it starts as that does.
            let holder = self.home.join("bin/sshd-session");
            if !holder.exists() {
                std::os::unix::fs::symlink("/bin/sh", &holder).unwrap();
            }
            let launch = Launch {
                program: holder,
                ..launch
            };
            let args = vec!["-c".to_string(), "sh; true".to_string()];
            let (process, mut receiver) = Process::spawn(&launch, &args, &self.home).unwrap();
            process.send(script(start));
            let arrival = arrive(&mut receiver, Duration::from_secs(30));
            (process, receiver, arrival)
        }

        /// Where the note of chat `key`'s agent is kept.
        fn note(&self, key: &str) -> PathBuf {
            self.home.join(".cache/nexus/agents").join(key)
        }
    }

    /// Waits a while for `done` to come true.
    fn eventually(mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    fn next_line(receiver: &mut UnboundedReceiver<Output>) -> String {
        use futures::StreamExt as _;
        match futures::executor::block_on(receiver.next()) {
            Some(Output::Line(line)) => line,
            Some(Output::Exited { code, errors, .. }) => format!("exited {code:?} {errors}"),
            None => "closed".to_string(),
        }
    }

    #[test]
    fn the_agent_starts_in_its_folder_and_then_hears_what_is_sent() {
        let machine = Machine::new("starts");
        let args = vec!["-p".to_string(), "it's \"quoted\"".to_string()];
        let dir = machine.home.join("code/app");
        let (process, mut receiver, arrival) = machine.run(&Start {
            program: "agent",
            args: &args,
            env: &[("NEXUS_TEST", "a b")],
            dir: Some(&dir),
            log_of: None,
            key: None,
        });
        let arrival = arrival.unwrap();
        assert_eq!(arrival.home.as_deref(), Some(machine.home.as_path()));
        assert_eq!(arrival.dir.as_deref(), Some(dir.as_path()));
        assert!(!arrival.dir_missing);
        assert_eq!(arrival.log, None);
        assert_eq!(
            next_line(&mut receiver),
            format!("in {} with -p it's \"quoted\" and a b", dir.display())
        );
        // Only now is anything sent, and all of it reaches the agent.
        process.send(r#"{"type":"user"}"#.into());
        process.send("second".into());
        assert_eq!(next_line(&mut receiver), r#"{"type":"user"}"#);
        assert_eq!(next_line(&mut receiver), "second");
    }

    #[test]
    fn a_folder_is_found_from_home_and_one_that_is_gone_is_said_to_be() {
        let machine = Machine::new("folders");
        let start = |dir: Option<&Path>| {
            let (_process, _receiver, arrival) = machine.run(&Start {
                program: "agent",
                args: &[],
                env: &[],
                dir,
                log_of: None,
                key: None,
            });
            arrival.unwrap()
        };
        // No folder is the home folder.
        let arrival = start(None);
        assert_eq!(arrival.dir.as_deref(), Some(machine.home.as_path()));
        assert!(!arrival.dir_missing);
        // `~/…` and a bare name are both under it.
        for dir in ["~/code/app", "code/app"] {
            let arrival = start(Some(Path::new(dir)));
            assert_eq!(arrival.dir, Some(machine.home.join("code/app")), "{dir}");
            assert!(!arrival.dir_missing, "{dir}");
        }
        assert_eq!(start(Some(Path::new("~"))).dir.as_deref(), Some(machine.home.as_path()));
        // One that is not there leaves the agent in the home folder.
        let arrival = start(Some(Path::new("/no/such/folder")));
        assert_eq!(arrival.dir.as_deref(), Some(machine.home.as_path()));
        assert!(arrival.dir_missing);
    }

    #[test]
    fn a_chats_earlier_agent_is_stopped_when_it_is_started_again() {
        let machine = Machine::new("again");
        let start = |key: &'static str| {
            let (process, mut receiver, arrival) = machine.run(&Start {
                program: "agent",
                args: &[],
                env: &[],
                dir: None,
                log_of: None,
                key: Some(key),
            });
            arrival.unwrap();
            assert!(next_line(&mut receiver).starts_with("in "));
            (process, receiver)
        };
        let (_first, mut first_said) = start("chat-1");
        let (other, mut other_said) = start("chat-2");
        assert!(machine.note("chat-1").is_file());
        // The same chat's agent, started again, as after a connection was
        // lost without the machine noticing: the one left there is ended.
        let (second, mut second_said) = start("chat-1");
        assert!(next_line(&mut first_said).starts_with("exited "));
        // The new one runs, and another chat's was left alone.
        for (process, said) in [(&second, &mut second_said), (&other, &mut other_said)] {
            process.send("still here".into());
            assert_eq!(next_line(said), "still here");
        }
        // An agent that ends takes its note with it.
        drop(second);
        assert!(eventually(|| !machine.note("chat-1").exists()));
        assert!(machine.note("chat-2").is_file());
        // A name that could reach outside the folder of notes is not used.
        let text = script(&Start {
            program: "agent",
            args: &[],
            env: &[],
            dir: None,
            log_of: None,
            key: Some("../../etc/passwd"),
        });
        assert!(text.contains("\nnexus_key=''\n"), "{text}");
    }

    #[test]
    fn an_agent_is_stopped_when_its_connection_is_gone() {
        let machine = Machine::new("gone");
        let (process, mut receiver, arrival) = machine.run(&Start {
            program: "agent",
            args: &[],
            env: &[],
            dir: None,
            log_of: None,
            key: Some("chat-1"),
        });
        arrival.unwrap();
        assert!(next_line(&mut receiver).starts_with("in "));
        // What held the connection goes, and nothing else: the agent's
        // pipes stay open, as a command it was running would keep it going.
        unsafe {
            libc::kill(process.pid() as libc::pid_t, libc::SIGKILL);
        }
        let mut ended = false;
        assert!(eventually(|| {
            ended = ended || matches!(receiver.try_recv(), Ok(Output::Exited { .. }));
            ended
        }));
        assert!(eventually(|| !machine.note("chat-1").exists()));
    }

    #[test]
    fn a_missing_agent_is_told_from_a_dropped_connection() {
        let machine = Machine::new("missing");
        let (_process, _receiver, arrival) = machine.run(&Start {
            program: "no-such-agent",
            args: &[],
            env: &[],
            dir: None,
            log_of: None,
            key: None,
        });
        assert_eq!(arrival, Err(Failure::Missing));

        // What `ssh` leaves with when it cannot connect.
        let failed = |script: &str| {
            let launch = Launch {
                program: PathBuf::from("/bin/sh"),
                env: Vec::new(),
            };
            let args = vec!["-c".to_string(), script.to_string()];
            let (_process, mut receiver) = Process::spawn(&launch, &args, Path::new("/")).unwrap();
            arrive(&mut receiver, Duration::from_secs(30))
        };
        assert_eq!(
            failed("echo 'ssh: connect to host box port 22: Connection refused' >&2; exit 255"),
            Err(Failure::Unreachable("ssh: connect to host box port 22: Connection refused".into()))
        );
        assert_eq!(failed("echo 'sh: not found' >&2; exit 1"), Err(Failure::Stopped("sh: not found".into())));
        // One that never says it is ready is given up on.
        let launch = Launch {
            program: PathBuf::from("/bin/sh"),
            env: Vec::new(),
        };
        let args = vec!["-c".to_string(), "echo chatter; sleep 30".to_string()];
        let (_process, mut receiver) = Process::spawn(&launch, &args, Path::new("/")).unwrap();
        assert_eq!(arrive(&mut receiver, Duration::from_millis(300)), Err(Failure::Silent));
    }

    #[test]
    fn a_chats_log_comes_back_before_the_agent_starts() {
        let machine = Machine::new("log");
        let project = machine.home.join(".claude/projects/-home-me-code");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("abc-123.jsonl"), "{\"type\":\"user\"}\n{\"type\":\"assistant\"}\n").unwrap();
        let start = |chat: &str| {
            let (_process, mut receiver, arrival) = machine.run(&Start {
                program: "agent",
                args: &[],
                env: &[],
                dir: None,
                log_of: Some(chat),
                key: None,
            });
            (arrival.unwrap(), next_line(&mut receiver))
        };
        let (arrival, first) = start("abc-123");
        assert_eq!(
            arrival.log,
            Some(("{\"type\":\"user\"}\n{\"type\":\"assistant\"}\n".to_string(), false))
        );
        // The log's lines are not taken for the agent's.
        assert!(first.starts_with("in "), "{first}");
        // A chat with no log there starts all the same.
        let (arrival, first) = start("never-was");
        assert_eq!(arrival.log, None);
        assert!(first.starts_with("in "), "{first}");
    }

    #[test]
    fn the_connection_holds_whatever_the_configuration_says() {
        let target = SshTarget::parse("ssh -t -p 2222 me@box tmux attach").unwrap();
        let args = ssh_args(&target);
        // The person's own words, without their command, then no terminal.
        assert_eq!(args[args.len() - 6..], ["-t", "-p", "2222", "me@box", "-T", "sh"]);
        // Options given first win over the configuration's.
        let options: Vec<&str> = args
            .chunks(2)
            .take_while(|pair| pair[0] == "-o")
            .map(|pair| pair[1].as_str())
            .collect();
        assert!(options.contains(&"BatchMode=yes"));
        assert!(options.contains(&"RemoteCommand=none"));
        assert!(options.contains(&"ForwardAgent=no"));
        assert_eq!(options.len() * 2 + 6, args.len());
    }

    #[test]
    fn failures_are_said_in_words() {
        let say = |failure: Failure| failure.message("Claude Code", "claude", "build-box");
        assert_eq!(
            say(Failure::Missing),
            "Claude Code isn't installed on build-box, or isn't on its PATH. Install the `claude` command there, then restart."
        );
        assert_eq!(
            say(Failure::Unreachable("ssh: connect to host 10.0.0.9 port 22: Operation timed out".into())),
            "Couldn't connect to build-box: ssh: connect to host 10.0.0.9 port 22: Operation timed out"
        );
        let denied = say(Failure::Unreachable("me@box: Permission denied (publickey,password).".into()));
        assert!(denied.contains("connect in a terminal here first"), "{denied}");
        assert_eq!(say(Failure::Stopped(String::new())), "build-box closed the connection before Claude Code started.");
        assert_eq!(say(Failure::Silent), "build-box didn't answer in time.");
        assert_eq!(last_said("first\n\n  last one  \n\n"), "last one");
        // As an agent's log lines come, colored for a terminal.
        assert_eq!(
            last_said("\u{1b}[2m2026-12-09T17:27:49Z\u{1b}[0m \u{1b}[31mERROR\u{1b}[0m no sandbox\n"),
            "2026-12-09T17:27:49Z ERROR no sandbox"
        );

        // What the agent last wrote says nothing of a lost connection.
        assert_eq!(
            lost_message("build-box", "\u{1b}[31mERROR\u{1b}[0m codex_app_server: no sandbox found\n"),
            "The connection to build-box was lost."
        );
        assert_eq!(lost_message("build-box", ""), "The connection to build-box was lost.");
        assert_eq!(
            lost_message("build-box", "warming up\nTimeout, server 10.0.0.9 not responding.\n"),
            "The connection to build-box was lost: Timeout, server 10.0.0.9 not responding."
        );
        assert_eq!(
            lost_message("build-box", "client_loop: send disconnect: Broken pipe\n"),
            "The connection to build-box was lost: client_loop: send disconnect: Broken pipe"
        );
    }

    #[test]
    fn folders_there_are_shown_and_named_from_home() {
        let home = Path::new("/home/me");
        assert_eq!(display_dir(Path::new("/home/me"), Some(home)), "~");
        assert_eq!(display_dir(Path::new("/home/me/code/app"), Some(home)), "~/code/app");
        assert_eq!(display_dir(Path::new("/home/meera"), Some(home)), "/home/meera");
        assert_eq!(display_dir(Path::new("/srv/app"), Some(home)), "/srv/app");
        assert_eq!(display_dir(Path::new("/srv/app"), None), "/srv/app");

        let dir = Path::new("/home/me/code");
        assert_eq!(folder_named("/srv/app", dir), Path::new("/srv/app"));
        assert_eq!(folder_named(" ~/notes ", dir), Path::new("~/notes"));
        assert_eq!(folder_named("~", dir), Path::new("~"));
        assert_eq!(folder_named("app", dir), Path::new("/home/me/code/app"));
        assert_eq!(folder_named("../other", dir), Path::new("/home/me/code/../other"));
        // Before the machine has said where the chat is, from its home.
        assert_eq!(folder_named("app", Path::new("")), Path::new("app"));
    }
}
