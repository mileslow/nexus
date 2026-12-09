//! Machines reached over SSH: what to hand `ssh` to reach one, and the
//! hosts named in the user's SSH configuration.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::platform::home_dir;
use crate::terminal::shell::{quote, Kind};

/// The `ssh` options that take a value, which is then not the destination.
const VALUE_OPTIONS: &str = "BbcDEeFIiJLlmOoPpQRSWw";

/// How deep one configuration file may include another, as in OpenSSH.
const MAX_INCLUDE_DEPTH: usize = 16;

/// A machine to connect to: the words that follow `ssh` on a command line,
/// such as `render-dev` or `-p 2222 ubuntu@10.0.0.5`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SshTarget {
    args: Vec<String>,
}

impl SshTarget {
    /// The machine a host named in the SSH configuration stands for.
    pub fn host(name: &str) -> Option<Self> {
        Self::from_args(vec![name.to_string()])
    }

    /// Reads what was typed as an `ssh` command line, with or without the
    /// `ssh` itself. Nothing comes back unless it names a destination.
    pub fn parse(text: &str) -> Option<Self> {
        let mut args = split_words(text, home_dir().as_deref())?;
        if args.first().is_some_and(|word| word == "ssh") {
            args.remove(0);
        }
        Self::from_args(args)
    }

    fn from_args(args: Vec<String>) -> Option<Self> {
        let target = Self { args };
        target.is_valid().then_some(target)
    }

    /// Whether there is a destination to connect to. One read from a saved
    /// file may have none.
    pub fn is_valid(&self) -> bool {
        destination_index(&self.args).is_some()
    }

    /// The words to hand `ssh`.
    pub fn args(&self) -> &[String] {
        &self.args
    }

    /// Where it connects to, as it was written: `render-dev`,
    /// `ubuntu@10.0.0.5`.
    pub fn destination(&self) -> &str {
        destination_index(&self.args)
            .map(|index| self.args[index].as_str())
            .unwrap_or_default()
    }

    /// The whole command, as it would be typed: `ssh -p 2222 ubuntu@10.0.0.5`.
    pub fn command(&self) -> String {
        let mut command = String::from("ssh");
        for word in &self.args {
            command.push(' ');
            command.push_str(&quote(word, Kind::Posix));
        }
        command
    }

    /// Whether this is a destination and nothing else, as a host picked
    /// from the SSH configuration is.
    pub fn is_bare(&self) -> bool {
        self.args.len() == 1
    }

    /// The words that reach the machine and no more: its options and the
    /// destination, without a command typed after them to run there.
    /// Something else can then be run there in that command's place.
    pub fn connection_args(&self) -> Vec<String> {
        let Some(destination) = destination_index(&self.args) else {
            return self.args.clone();
        };
        let (reach, rest) = self.args.split_at(destination + 1);
        // Options may follow the destination too; the first word after it
        // that is not one starts the command.
        let options = destination_index(rest).unwrap_or(rest.len());
        // A `--` only marks where the options stop, and more follow here.
        reach
            .iter()
            .chain(&rest[..options])
            .filter(|word| *word != "--")
            .cloned()
            .collect()
    }

    /// The words for `ssh` that run `command` on the machine in a terminal
    /// of its own, with the PATH a terminal there has, rather than leaving
    /// a shell open there.
    pub fn running(&self, command: &str) -> Vec<String> {
        let mut args = self.connection_args();
        args.push("-t".into());
        // Read by the shell the machine signs the person in to: a login
        // shell, started as a terminal starts it, knows where their
        // commands are kept.
        args.push(format!(
            "exec \"$SHELL\" -l -i -c {}",
            quote(command, Kind::Posix)
        ));
        args
    }
}

/// Whether `text` can only be meant as a machine to connect to, rather than
/// as words to search for: an `ssh` command, or a destination with its user.
pub fn names_a_machine(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let first = words.next().unwrap_or_default();
    (first == "ssh" && words.next().is_some()) || text.split_whitespace().any(|word| {
        word.split_once('@')
            .is_some_and(|(user, host)| !user.is_empty() && !host.is_empty())
    })
}

/// Whether `text` could be the name or address of one machine: a single
/// word of the characters those are written in.
pub fn looks_like_a_host(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && !text.starts_with('-')
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'))
}

/// Where in `args` the destination is: the first word that is neither an
/// option nor an option's value.
fn destination_index(args: &[String]) -> Option<usize> {
    let mut index = 0;
    while index < args.len() {
        let word = args[index].as_str();
        if word == "--" {
            // What follows it is the destination, which `ssh` refuses if
            // it reads as an option; so is it here, as other words may be
            // put in the `--`'s place.
            return args
                .get(index + 1)
                .is_some_and(|word| !word.is_empty() && !word.starts_with('-'))
                .then_some(index + 1);
        }
        let Some(flags) = word.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            return (!word.is_empty() && word != "-").then_some(index);
        };
        // Options can be run together (`-At`). The first one that takes a
        // value ends the run: the value is the rest of the word, or when
        // nothing is left of it, the next word.
        let value_in_next_word = flags
            .char_indices()
            .find(|(_, flag)| VALUE_OPTIONS.contains(*flag))
            .is_some_and(|(at, flag)| at + flag.len_utf8() == flags.len());
        index += if value_in_next_word { 2 } else { 1 };
    }
    None
}

/// Splits text into words the way a shell would: on spaces, with quotes
/// keeping words together, and a leading `~/` standing for `home`. A
/// backslash makes the space, quote or backslash after it part of the word;
/// before anything else it is itself, as in a Windows path. Nothing comes
/// back when a quote is left open.
fn split_words(text: &str, home: Option<&Path>) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    // Whether a word is under way; `''` is a word with nothing in it.
    let mut started = false;
    // Whether the word so far is as typed, with nothing quoted.
    let mut plain = true;
    let mut finish = |word: &mut String, plain: bool| {
        let taken = std::mem::take(word);
        let expanded = match (plain, home, taken.strip_prefix('~')) {
            (true, Some(home), Some(rest)) if rest.is_empty() || rest.starts_with('/') => {
                format!("{}{rest}", home.to_string_lossy())
            }
            _ => taken,
        };
        words.push(expanded);
    };
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if started {
                    finish(&mut word, plain);
                    started = false;
                    plain = true;
                }
            }
            '\'' => {
                started = true;
                plain = false;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                started = true;
                plain = false;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            c @ ('"' | '\\' | '$' | '`') => word.push(c),
                            c => {
                                word.push('\\');
                                word.push(c);
                            }
                        },
                        c => word.push(c),
                    }
                }
            }
            '\\' => {
                started = true;
                match chars.clone().next() {
                    Some(next) if next.is_whitespace() || matches!(next, '\'' | '"' | '\\') => {
                        plain = false;
                        word.push(next);
                        chars.next();
                    }
                    _ => word.push('\\'),
                }
            }
            c => {
                started = true;
                word.push(c);
            }
        }
    }
    if started {
        finish(&mut word, plain);
    }
    Some(words)
}

/// A host named in the SSH configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigHost {
    /// The name `ssh` is given to reach it.
    pub name: String,
    /// The `User` it is set to sign in as, if one is.
    pub user: Option<String>,
    /// The `HostName` it really connects to, if that differs from its name.
    pub hostname: Option<String>,
}

impl ConfigHost {
    /// Where the name leads, when the configuration says more than the name
    /// does: `ubuntu@ec2-3-140-185-130.compute.amazonaws.com`.
    pub fn address(&self) -> Option<String> {
        match (&self.user, &self.hostname) {
            (Some(user), Some(hostname)) => Some(format!("{user}@{hostname}")),
            (Some(user), None) => Some(format!("{user}@{}", self.name)),
            (None, Some(hostname)) => Some(hostname.clone()),
            (None, None) => None,
        }
    }
}

/// The hosts named in the user's SSH configuration, in the order they are
/// written there.
pub fn config_hosts() -> Vec<ConfigHost> {
    let Some(home) = home_dir() else {
        return Vec::new();
    };
    let folder = home.join(".ssh");
    let mut hosts = Vec::new();
    read_config(&folder.join("config"), &folder, &home, 0, &mut hosts);
    hosts
}

/// Adds the hosts in the configuration file at `path`, and in the files it
/// includes, to `hosts`.
fn read_config(path: &Path, folder: &Path, home: &Path, depth: usize, hosts: &mut Vec<ConfigHost>) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    parse_config(&text, hosts, &mut |include, hosts| {
        if depth >= MAX_INCLUDE_DEPTH {
            return;
        }
        // Included files are named from the configuration's folder.
        let pattern = match include.strip_prefix('~') {
            Some(rest) if rest.starts_with(['/', '\\']) => home.join(&rest[1..]),
            _ => folder.join(include),
        };
        for file in expand_wildcards(&pattern) {
            read_config(&file, folder, home, depth + 1, hosts);
        }
    });
}

/// Adds the hosts named in one configuration file's text to `hosts`,
/// handing each file it asks to include to `include` where it asks. A host
/// is listed once, where it is first named; patterns such as
/// `*.example.com` name no one machine and are left out.
fn parse_config(
    text: &str,
    hosts: &mut Vec<ConfigHost>,
    include: &mut dyn FnMut(&str, &mut Vec<ConfigHost>),
) {
    // The hosts the settings being read belong to, by their place in `hosts`.
    let mut current: Vec<usize> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // A keyword and its arguments are split by spaces or by one `=`.
        let split = line
            .find(|c: char| c.is_whitespace() || c == '=')
            .unwrap_or(line.len());
        let keyword = line[..split].to_ascii_lowercase();
        let rest = line[split..].trim_start();
        let rest = rest.strip_prefix('=').unwrap_or(rest);
        let Some(values) = split_words(rest, None) else {
            continue;
        };
        // What follows a `#` standing as a word of its own is a comment.
        let values: Vec<String> = values
            .into_iter()
            .take_while(|value| !value.starts_with('#'))
            .collect();
        match keyword.as_str() {
            "host" => {
                current.clear();
                for name in values {
                    if !is_one_machine(&name) {
                        continue;
                    }
                    let index = match hosts.iter().position(|host| host.name == name) {
                        Some(index) => index,
                        None => {
                            hosts.push(ConfigHost {
                                name,
                                user: None,
                                hostname: None,
                            });
                            hosts.len() - 1
                        }
                    };
                    current.push(index);
                }
            }
            // Its settings are for whatever it matches, not a named host.
            "match" => current.clear(),
            "include" => {
                for file in &values {
                    include(file, hosts);
                }
            }
            // As in `ssh`, the first value given for a host is the one used.
            "user" => {
                if let Some(user) = values.into_iter().next() {
                    for &index in &current {
                        hosts[index].user.get_or_insert_with(|| user.clone());
                    }
                }
            }
            "hostname" => {
                if let Some(hostname) = values.into_iter().next() {
                    for &index in &current {
                        let host = &mut hosts[index];
                        if host.hostname.is_none() && hostname != host.name && hostname != "%h" {
                            host.hostname = Some(hostname.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Whether a `Host` argument names one machine, rather than being a pattern
/// that many names fit or an exception to one.
fn is_one_machine(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-') && !name.contains(['*', '?', '!', ','])
}

/// The files a path names once the `*` and `?` in it are filled in, in
/// name order.
fn expand_wildcards(pattern: &Path) -> Vec<PathBuf> {
    let mut found = vec![PathBuf::new()];
    for part in pattern.components() {
        let part = part.as_os_str();
        let text = part.to_string_lossy();
        if !text.contains(['*', '?']) {
            for path in &mut found {
                path.push(part);
            }
            continue;
        }
        let mut next = Vec::new();
        for folder in &found {
            let Ok(entries) = std::fs::read_dir(folder) else {
                continue;
            };
            let mut names: Vec<_> = entries
                .flatten()
                .map(|entry| entry.file_name())
                .filter(|name| {
                    let name = name.to_string_lossy();
                    // As in a shell, a wildcard does not find hidden files.
                    (!name.starts_with('.') || text.starts_with('.'))
                        && wildcard_matches(&text, &name)
                })
                .collect();
            names.sort();
            next.extend(names.into_iter().map(|name| folder.join(name)));
        }
        found = next;
    }
    let mut seen = HashSet::new();
    found.retain(|path| path.is_file() && seen.insert(path.clone()));
    found
}

/// Whether `name` fits `pattern`, in which `*` stands for any run of
/// characters and `?` for any one.
fn wildcard_matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    // Where to pick up again when the text after the last `*` stops fitting.
    let mut retry: Option<(usize, usize)> = None;
    let (mut p, mut n) = (0, 0);
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            retry = Some((p, n));
            p += 1;
        } else if let Some((star, at)) = retry {
            retry = Some((star, at + 1));
            p = star + 1;
            n = at + 1;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(text: &str) -> SshTarget {
        SshTarget::parse(text).unwrap_or_else(|| panic!("{text:?} names no machine"))
    }

    #[test]
    fn a_typed_command_is_read_as_ssh_would_read_it() {
        assert_eq!(target("render-dev").args(), ["render-dev"]);
        assert_eq!(target("  ssh   render-dev ").args(), ["render-dev"]);
        assert_eq!(target("ubuntu@10.0.0.5").destination(), "ubuntu@10.0.0.5");
        // Options and their values are not the destination, wherever they
        // are written and however they are run together.
        for text in [
            "ssh -p 2222 ubuntu@10.0.0.5",
            "ssh ubuntu@10.0.0.5 -p 2222",
            "-p2222 ubuntu@10.0.0.5",
            "-Ap 2222 ubuntu@10.0.0.5",
            "-A -o StrictHostKeyChecking=no -J jump ubuntu@10.0.0.5",
            "-- ubuntu@10.0.0.5",
        ] {
            assert_eq!(target(text).destination(), "ubuntu@10.0.0.5", "{text}");
        }
        // A command to run there follows the destination.
        assert_eq!(target("ssh -t box tmux attach").destination(), "box");
        // Quotes keep a word together, as copied from a cloud console.
        let quoted = target(r#"ssh -i "my keys/dev.pem" ec2-user@box"#);
        assert_eq!(quoted.args(), ["-i", "my keys/dev.pem", "ec2-user@box"]);
        assert_eq!(quoted.command(), "ssh -i 'my keys/dev.pem' ec2-user@box");
        assert!(!quoted.is_bare());
        assert!(target("box").is_bare());
    }

    #[test]
    fn a_command_typed_after_the_machine_can_be_replaced() {
        let reach = |text: &str| target(text).connection_args().join(" ");
        assert_eq!(reach("render-dev"), "render-dev");
        assert_eq!(reach("-p 2222 me@box"), "-p 2222 me@box");
        // What was to run there is left off, and only that.
        assert_eq!(reach("ssh -t box tmux attach -t main"), "-t box");
        assert_eq!(reach("me@box -p 2222 -A"), "me@box -p 2222 -A");
        assert_eq!(reach("me@box -p 2222 htop -d 5"), "me@box -p 2222");
        assert_eq!(reach("-J jump box -- ls -la"), "-J jump box");
        assert_eq!(reach("-- box uptime"), "box");

        // Run in a terminal there, by the shell the machine signs in to.
        assert_eq!(
            target("-p 2222 me@box top").running("claude auth login"),
            ["-p", "2222", "me@box", "-t", r#"exec "$SHELL" -l -i -c 'claude auth login'"#]
        );
        let quoted = target("box").running("cd 'my code' && claude");
        assert_eq!(quoted[2], r#"exec "$SHELL" -l -i -c 'cd '\''my code'\'' && claude'"#);
    }

    #[test]
    fn text_without_a_destination_names_no_machine() {
        for text in ["", "   ", "ssh", "-p 2222", "ssh -v", "-i", "--", "-", "'unclosed"] {
            assert_eq!(SshTarget::parse(text), None, "{text:?}");
        }
        assert_eq!(SshTarget::host(""), None);
        assert_eq!(SshTarget::host("-oProxyCommand=x"), None);
        assert_eq!(SshTarget::parse("-- -oProxyCommand=x"), None);
        assert_eq!(SshTarget::parse("ssh -p 22 -- -oProxyCommand=x box"), None);
        // One read back from a saved file is checked the same way.
        let saved: SshTarget = serde_json::from_str(r#"["-p", "22"]"#).unwrap();
        assert!(!saved.is_valid());
        assert_eq!(saved.destination(), "");
        let saved: SshTarget = serde_json::from_str(r#"["-p", "22", "box"]"#).unwrap();
        assert!(saved.is_valid());
        assert_eq!(serde_json::to_string(&saved).unwrap(), r#"["-p","22","box"]"#);
    }

    #[test]
    fn words_split_as_in_a_shell() {
        let home = Path::new("/Users/me");
        let words = |text: &str| split_words(text, Some(home)).unwrap();
        assert_eq!(words(r"a\ b 'c d' e"), ["a b", "c d", "e"]);
        assert_eq!(words(r#""it's" 'say "hi"' "a\"b" "a\nb""#), ["it's", r#"say "hi""#, r#"a"b"#, r"a\nb"]);
        assert_eq!(words("-i ~/.ssh/key.pem ~ ~user"), ["-i", "/Users/me/.ssh/key.pem", "/Users/me", "~user"]);
        // A quoted `~` is meant as written.
        assert_eq!(words("'~/x' a~/b"), ["~/x", "a~/b"]);
        assert_eq!(words("'' x"), ["", "x"]);
        assert_eq!(split_words("\"open", Some(home)), None);
        // A backslash that escapes nothing is part of the word.
        assert_eq!(words(r"-i C:\keys\dev.pem a\\b end\"), ["-i", r"C:\keys\dev.pem", r"a\b", "end\\"]);
    }

    #[test]
    fn typed_text_is_told_from_a_search() {
        assert!(names_a_machine("ubuntu@10.0.0.5"));
        assert!(names_a_machine("ssh render-dev"));
        assert!(names_a_machine("-p 2222 me@box"));
        // Words to search for, not somewhere to connect to.
        assert!(!names_a_machine("render dev"));
        assert!(!names_a_machine("ssh"));
        assert!(!names_a_machine("ssh "));
        assert!(!names_a_machine("@"));
        assert!(!names_a_machine("me@"));

        assert!(looks_like_a_host("10.0.0.5"));
        assert!(looks_like_a_host("vm-1.example.com"));
        assert!(looks_like_a_host("[::1]"));
        assert!(!looks_like_a_host("two words"));
        assert!(!looks_like_a_host("-v"));
        assert!(!looks_like_a_host(""));
    }

    #[test]
    fn hosts_are_read_from_a_configuration() {
        let text = r#"
# Machines at work
Host render-dev
    HostName ec2-3-140-185-130.us-east-2.compute.amazonaws.com
    User ubuntu
    IdentityFile ~/.ssh/render.pem

Host=build  "staging box"   # two names, one block
  hostname = 10.0.0.7
  User deploy
  User ignored

Host *.internal !bastion.internal
    User admin

Host bastion
    HostName bastion
    Port 2222

Match host render-dev
    User someone-else

Include config.d/* ~/.orbstack/ssh/config

Host render-dev
    User later
HOST -bad
"#;
        let mut hosts = Vec::new();
        let mut includes = Vec::new();
        parse_config(text, &mut hosts, &mut |file, _| includes.push(file.to_string()));
        assert_eq!(includes, ["config.d/*", "~/.orbstack/ssh/config"]);
        let names: Vec<&str> = hosts.iter().map(|host| host.name.as_str()).collect();
        assert_eq!(names, ["render-dev", "build", "staging box", "bastion"]);
        assert_eq!(
            hosts[0].address().as_deref(),
            Some("ubuntu@ec2-3-140-185-130.us-east-2.compute.amazonaws.com")
        );
        assert_eq!(hosts[1].address().as_deref(), Some("deploy@10.0.0.7"));
        assert_eq!(hosts[2].address().as_deref(), Some("deploy@10.0.0.7"));
        // A HostName that only repeats the name says nothing more.
        assert_eq!(hosts[3].address(), None);
    }

    #[test]
    fn included_files_are_followed() {
        let folder = std::env::temp_dir().join(format!("nexus-ssh-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("config.d/deep")).unwrap();
        std::fs::create_dir_all(folder.join("home/vms/a")).unwrap();
        std::fs::create_dir_all(folder.join("home/vms/b")).unwrap();
        let write = |name: &str, text: &str| std::fs::write(folder.join(name), text).unwrap();
        write(
            "config",
            "Host first\nInclude config.d/*.conf missing ~/vms/*/ssh.config\nHost main\n  User me\n",
        );
        write("config.d/b.conf", "Host from-b\n");
        write("config.d/a.conf", "Host from-a\nInclude config.d/deep/more\n");
        write("config.d/skipped.txt", "Host skipped\n");
        write("config.d/.hidden.conf", "Host hidden\n");
        write("config.d/deep/more", "Host deeper\n");
        write("home/vms/a/ssh.config", "Host vm-a\n");
        write("home/vms/b/ssh.config", "Host vm-b\n");
        write("loop", "Host looped\nInclude loop\n");

        let home = folder.join("home");
        let names = |file: &str| -> Vec<String> {
            let mut hosts = Vec::new();
            read_config(&folder.join(file), &folder, &home, 0, &mut hosts);
            hosts.into_iter().map(|host| host.name).collect()
        };
        // A file's hosts are listed where the file is included.
        assert_eq!(
            names("config"),
            ["first", "from-a", "deeper", "from-b", "vm-a", "vm-b", "main"]
        );
        // A file that includes itself is given up on, its host listed once.
        assert_eq!(names("loop"), ["looped"]);
        assert!(names("no-such-file").is_empty());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn wildcards_match_file_names() {
        assert!(wildcard_matches("*", "anything"));
        assert!(wildcard_matches("*.conf", "a.conf"));
        assert!(wildcard_matches("a*b*c", "aXXbYYc"));
        assert!(wildcard_matches("a*b*c", "abbc"));
        assert!(wildcard_matches("vm-?", "vm-1"));
        assert!(wildcard_matches("", ""));
        assert!(!wildcard_matches("*.conf", "a.txt"));
        assert!(!wildcard_matches("vm-?", "vm-12"));
        assert!(!wildcard_matches("a*b", "ab-"));
    }
}
