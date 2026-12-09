//! Which shell a terminal runs, and how to hand it a command.

use std::path::Path;

/// The families of shell, which differ in how they take a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `zsh`, `bash`, `fish` and the like.
    Posix,
    PowerShell,
    Cmd,
}

impl Kind {
    pub fn of(program: &str) -> Self {
        let name = Path::new(program)
            .file_stem()
            .map(|name| name.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        match name.as_str() {
            "pwsh" | "powershell" => Kind::PowerShell,
            "cmd" => Kind::Cmd,
            _ => Kind::Posix,
        }
    }
}

/// The shell to start: the user's own on a Mac, PowerShell on Windows
/// (the newer `pwsh` when it is installed). `NEXUS_SHELL` overrides both.
pub fn program() -> String {
    let named = |name: &str| std::env::var(name).ok().filter(|shell| !shell.is_empty());
    if let Some(shell) = named("NEXUS_SHELL") {
        return shell;
    }
    if cfg!(windows) {
        let on_path = std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path).any(|folder| folder.join("pwsh.exe").is_file())
        });
        if on_path {
            "pwsh.exe"
        } else {
            "powershell.exe"
        }
        .to_string()
    } else {
        named("SHELL").unwrap_or_else(|| "/bin/zsh".to_string())
    }
}

/// Arguments that start `program` interactively. With a command, the shell
/// runs it first and is still there when it exits.
pub fn arguments(program: &str, command: Option<&str>) -> Vec<String> {
    let args: Vec<&str> = match (Kind::of(program), command) {
        // A login shell loads the user's PATH, so agent CLIs resolve.
        (Kind::Posix, None) => vec!["-l"],
        (Kind::Posix, Some(command)) => {
            let stay = format!("{command}; exec {} -l -i", quote(program, Kind::Posix));
            return vec!["-l".into(), "-i".into(), "-c".into(), stay];
        }
        (Kind::PowerShell, None) => vec!["-NoLogo"],
        (Kind::PowerShell, Some(command)) => vec!["-NoLogo", "-NoExit", "-Command", command],
        (Kind::Cmd, None) => vec![],
        (Kind::Cmd, Some(command)) => vec!["/K", command],
    };
    args.into_iter().map(str::to_string).collect()
}

/// What a terminal on another machine runs under `/bin/sh`, with the words
/// for `ssh` as its arguments. `ssh` gives 255 when it could not connect or
/// the connection was lost: the reason stays on screen and Return tries
/// again. Leaving the other machine any other way ends the terminal.
const SSH_SESSION: &str = r#"while :; do ssh "$@"; code=$?; [ "$code" -eq 255 ] || exit "$code"; printf '\n\033[2m%s\033[0m ' 'Not connected. Press Return to try again.'; read -r reply || exit 255; done"#;

/// Arguments that start `program` on a connection to another machine:
/// `ssh` given `ssh_args`. Unlike a command, it leaves no shell on this
/// machine behind, which could be mistaken for the other one.
pub fn ssh_arguments(program: &str, ssh_args: &[String]) -> Vec<String> {
    let kind = Kind::of(program);
    let words = |kind: Kind| -> String {
        ssh_args
            .iter()
            .map(|word| format!(" {}", quote(word, kind)))
            .collect()
    };
    let args = match kind {
        // A login shell loads the user's PATH and keys, which `ssh` and the
        // commands its configuration runs may need.
        Kind::Posix => vec![
            "-l".into(),
            "-i".into(),
            "-c".into(),
            format!(
                "exec /bin/sh -c {} ssh{}",
                quote(SSH_SESSION, kind),
                words(kind)
            ),
        ],
        Kind::PowerShell => vec![
            "-NoLogo".into(),
            "-Command".into(),
            format!(
                "while ($true) {{ ssh{}; if ($LASTEXITCODE -ne 255) {{ exit $LASTEXITCODE }}; \
                 Write-Host ''; $null = Read-Host 'Not connected. Press Enter to try again' }}",
                words(kind)
            ),
        ],
        // It cannot loop on one line: the reason stays up until a key.
        Kind::Cmd => vec!["/C".into(), format!("ssh{} & pause", words(kind))],
    };
    args
}

/// Quotes `text` so the shell reads it as one word.
pub fn quote(text: &str, kind: Kind) -> String {
    let plain = |c: char| {
        c.is_ascii_alphanumeric()
            || matches!(c, '-' | '_' | '.' | '/' | ':' | '@')
            || (c == '\\' && kind != Kind::Posix)
    };
    if !text.is_empty() && text.chars().all(plain) {
        return text.to_string();
    }
    match kind {
        Kind::Posix => format!("'{}'", text.replace('\'', r"'\''")),
        Kind::PowerShell => format!("'{}'", text.replace('\'', "''")),
        Kind::Cmd => format!("\"{text}\""),
    }
}

/// Quotes `text` for the shell terminals start.
pub fn quote_for_default_shell(text: &str) -> String {
    let kind = if cfg!(windows) {
        Kind::of(&program())
    } else {
        Kind::Posix
    };
    quote(text, kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shells_are_recognized_by_program_name() {
        assert_eq!(Kind::of("/bin/zsh"), Kind::Posix);
        assert_eq!(Kind::of("pwsh.exe"), Kind::PowerShell);
        assert_eq!(Kind::of("PowerShell.exe"), Kind::PowerShell);
        assert_eq!(Kind::of("cmd.exe"), Kind::Cmd);
        assert_eq!(Kind::of("bash.exe"), Kind::Posix);
    }

    #[test]
    fn a_command_leaves_a_shell_behind() {
        assert_eq!(arguments("/bin/zsh", None), vec!["-l"]);
        assert_eq!(
            arguments("/bin/zsh", Some("claude")),
            vec!["-l", "-i", "-c", "claude; exec /bin/zsh -l -i"]
        );
        assert_eq!(arguments("pwsh.exe", None), vec!["-NoLogo"]);
        assert_eq!(
            arguments("powershell.exe", Some("claude --resume abc")),
            vec!["-NoLogo", "-NoExit", "-Command", "claude --resume abc"]
        );
        assert_eq!(arguments("cmd.exe", Some("codex")), vec!["/K", "codex"]);
    }

    #[test]
    fn a_connection_leaves_no_shell_behind() {
        let target = ["-p".to_string(), "2222".to_string(), "it's me@box".to_string()];
        let args = ssh_arguments("/bin/zsh", &target);
        assert_eq!(args[..3], ["-l", "-i", "-c"]);
        let command = &args[3];
        assert!(command.starts_with("exec /bin/sh -c '"), "{command}");
        // The words reach `ssh` as they are, whatever is in them.
        assert!(command.ends_with(r"' ssh -p 2222 'it'\''s me@box'"), "{command}");
        assert!(!command.contains("exec /bin/zsh"), "{command}");

        let args = ssh_arguments("pwsh.exe", &target);
        assert_eq!(args[..2], ["-NoLogo", "-Command"]);
        assert!(args[2].starts_with("while ($true) { ssh -p 2222 'it''s me@box'; if"), "{}", args[2]);
        assert!(!args.iter().any(|arg| arg == "-NoExit"));
        assert_eq!(
            ssh_arguments("cmd.exe", &["box".to_string()]),
            vec!["/C", "ssh box & pause"]
        );
    }

    /// Runs the session script with a stand-in for `ssh` that leaves with
    /// each of `codes` in turn, and Return pressed whenever it asks.
    #[cfg(unix)]
    fn run_session(codes: &str) -> (Option<i32>, String) {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let script = format!(
            r#"ssh() {{ printf 'ssh %s|' "$*"; code=${{CODES%% *}}; CODES=${{CODES#* }}; return "$code"; }}; {SSH_SESSION}"#
        );
        let mut child = Command::new("/bin/sh")
            .args(["-c", &script, "ssh", "-p", "2222", "me@box"])
            .env("CODES", format!("{codes} "))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("sh");
        // It may leave without reading any of this.
        let _ = child.stdin.take().unwrap().write_all(b"\n\n\n");
        let output = child.wait_with_output().unwrap();
        (output.status.code(), String::from_utf8_lossy(&output.stdout).into_owned())
    }

    #[cfg(unix)]
    #[test]
    fn a_lost_connection_is_tried_again_and_a_logout_ends_it() {
        // Leaving the other machine ends the terminal with its status.
        let (code, output) = run_session("0");
        assert_eq!(code, Some(0));
        assert_eq!(output, "ssh -p 2222 me@box|");
        let (code, _) = run_session("3");
        assert_eq!(code, Some(3));
        // A failed connection waits for Return, then connects again.
        let (code, output) = run_session("255 255 0");
        assert_eq!(code, Some(0));
        assert_eq!(output.matches("ssh -p 2222 me@box|").count(), 3);
        assert_eq!(output.matches("Not connected. Press Return to try again.").count(), 2);
        // With no one left to press Return, it gives up.
        let (code, output) = run_session("255 255 255 255 255");
        assert_eq!(code, Some(255));
        assert_eq!(output.matches("ssh -p").count(), 4);
    }

    #[test]
    fn quoting_follows_the_shell() {
        assert_eq!(quote("src/main.rs", Kind::Posix), "src/main.rs");
        assert_eq!(quote("it's; rm", Kind::Posix), r"'it'\''s; rm'");
        assert_eq!(
            quote(r"C:\src\main.rs", Kind::PowerShell),
            r"C:\src\main.rs"
        );
        assert_eq!(
            quote(r"C:\My Files\it's", Kind::PowerShell),
            r"'C:\My Files\it''s'"
        );
        assert_eq!(quote(r"C:\My Files", Kind::Cmd), r#""C:\My Files""#);
        assert_eq!(quote("", Kind::Posix), "''");
    }
}
