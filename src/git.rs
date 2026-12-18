//! The sidebar's Git section underneath: what has changed in the folder's
//! repository, and staging, committing, discarding and syncing it, run
//! through the `git` program much as VS Code's Source Control runs it.
//! Everything here blocks; run it off the UI thread.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The lists stop at this many files; a folder with more changed (a build
/// left untracked, say) says how many it leaves out.
const MAX_FILES: usize = 5000;

/// How a file differs, as one letter of `git status` reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    /// A file turned into a link, or the other way round.
    TypeChanged,
    /// New, and not yet known to git.
    Untracked,
    /// Changed on both sides of a merge, and waiting to be resolved.
    Conflicted,
}

impl Change {
    fn from_code(code: u8) -> Option<Change> {
        Some(match code {
            b'M' => Change::Modified,
            b'A' => Change::Added,
            b'D' => Change::Deleted,
            b'R' => Change::Renamed,
            b'C' => Change::Copied,
            b'T' => Change::TypeChanged,
            _ => return None,
        })
    }

    /// The letter VS Code marks the change with.
    pub fn letter(self) -> &'static str {
        match self {
            Change::Modified => "M",
            Change::Added => "A",
            Change::Deleted => "D",
            Change::Renamed => "R",
            Change::Copied => "C",
            Change::TypeChanged => "T",
            Change::Untracked => "U",
            Change::Conflicted => "!",
        }
    }

    /// What the letter stands for, for pointing at it.
    pub fn describe(self) -> &'static str {
        match self {
            Change::Modified => "Modified",
            Change::Added => "Added",
            Change::Deleted => "Deleted",
            Change::Renamed => "Renamed",
            Change::Copied => "Copied",
            Change::TypeChanged => "Type changed",
            Change::Untracked => "Untracked",
            Change::Conflicted => "Conflict",
        }
    }
}

/// A changed file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    /// Where it is from the repository's top folder, with `/` between
    /// folders. An untracked folder git lists whole, such as another
    /// repository inside this one, ends in `/`.
    pub path: String,
    /// Where a renamed or copied file came from.
    pub from: Option<String>,
    pub change: Change,
}

impl FileChange {
    pub fn is_folder(&self) -> bool {
        self.path.ends_with('/')
    }
}

/// Where the repository stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// The branch checked out; `None` while `HEAD` is detached.
    pub branch: Option<String>,
    /// The commit checked out, shortened; `None` before the first commit.
    pub commit: Option<String>,
    /// The branch this one pushes to and pulls from, such as `origin/main`.
    pub upstream: Option<String>,
    /// Commits here not yet pushed, and there not yet pulled, as of the
    /// last fetch.
    pub ahead: u32,
    pub behind: u32,
    /// Changes in the index, ready to commit.
    pub staged: Vec<FileChange>,
    /// Changes in the files themselves, new files included.
    pub unstaged: Vec<FileChange>,
    /// Files a merge, rebase or cherry-pick left in conflict.
    pub conflicts: Vec<FileChange>,
    /// Changed files left out of the lists, past [`MAX_FILES`].
    pub more: usize,
}

impl Status {
    pub fn is_clean(&self) -> bool {
        self.staged.is_empty()
            && self.unstaged.is_empty()
            && self.conflicts.is_empty()
            && self.more == 0
    }

    /// No commit yet: `HEAD` names a branch that has none.
    pub fn is_unborn(&self) -> bool {
        self.commit.is_none()
    }
}

/// Reads `git status --porcelain=v2 --branch -z`.
pub fn parse_status(output: &[u8]) -> Status {
    let text = String::from_utf8_lossy(output);
    let mut status = Status::default();
    let mut listed = 0usize;
    let mut records = text.split('\0');
    while let Some(record) = records.next() {
        if let Some(header) = record.strip_prefix("# ") {
            let (key, value) = header.split_once(' ').unwrap_or((header, ""));
            match key {
                "branch.oid" => {
                    status.commit = (value != "(initial)").then(|| value.chars().take(7).collect())
                }
                "branch.head" => status.branch = (value != "(detached)").then(|| value.to_string()),
                "branch.upstream" => status.upstream = Some(value.to_string()),
                "branch.ab" => {
                    for part in value.split(' ') {
                        if let Some(count) = part.strip_prefix('+') {
                            status.ahead = count.parse().unwrap_or(0);
                        } else if let Some(count) = part.strip_prefix('-') {
                            status.behind = count.parse().unwrap_or(0);
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        // Each record is a kind, its fields and then the path, which may
        // hold spaces of its own; a rename's old path is the next record.
        let (fields, path, from) = match record.as_bytes().first() {
            Some(b'1') => (9, record.splitn(9, ' ').nth(8), None),
            Some(b'2') => (10, record.splitn(10, ' ').nth(9), records.next()),
            Some(b'u') => (11, record.splitn(11, ' ').nth(10), None),
            Some(b'?') => (2, record.strip_prefix("? "), None),
            _ => continue,
        };
        let Some(path) = path.filter(|path| !path.is_empty()) else {
            continue;
        };
        let xy = record.split(' ').nth(1).unwrap_or("").as_bytes();
        let mut add = |list: &mut Vec<FileChange>, change: FileChange| {
            if listed < MAX_FILES {
                listed += 1;
                list.push(change);
            } else {
                status.more += 1;
            }
        };
        match fields {
            2 => add(
                &mut status.unstaged,
                FileChange {
                    path: path.to_string(),
                    from: None,
                    change: Change::Untracked,
                },
            ),
            11 => add(
                &mut status.conflicts,
                FileChange {
                    path: path.to_string(),
                    from: None,
                    change: Change::Conflicted,
                },
            ),
            _ if xy.len() == 2 => {
                if let Some(change) = Change::from_code(xy[0]) {
                    let from = from
                        .filter(|_| matches!(change, Change::Renamed | Change::Copied))
                        .map(str::to_string);
                    add(
                        &mut status.staged,
                        FileChange {
                            path: path.to_string(),
                            from,
                            change,
                        },
                    );
                }
                if let Some(change) = Change::from_code(xy[1]) {
                    add(
                        &mut status.unstaged,
                        FileChange {
                            path: path.to_string(),
                            from: None,
                            change,
                        },
                    );
                }
            }
            _ => {}
        }
    }
    for list in [
        &mut status.staged,
        &mut status.unstaged,
        &mut status.conflicts,
    ] {
        list.sort_by(|a, b| a.path.cmp(&b.path));
    }
    status
}

/// Something to do to the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Put these files' changes in the index, or mark conflicts resolved.
    Stage(Vec<String>),
    StageAll,
    /// Take these files' changes back out of the index.
    Unstage(Vec<String>),
    UnstageAll,
    /// Put these tracked files back as they are in the index.
    Discard(Vec<String>),
    /// Delete these untracked files.
    Delete(Vec<String>),
    /// Commit what is staged, or everything when `all`, with `message`.
    Commit {
        message: String,
        all: bool,
    },
    /// Pull what is new on the upstream branch, when it only adds to this
    /// one, then push what is new here.
    Sync,
    /// Push a branch that has no upstream yet to `remote`, and make it
    /// the upstream.
    Publish {
        remote: String,
        branch: String,
    },
}

impl Op {
    /// What is happening while it runs.
    pub fn doing(&self) -> &'static str {
        match self {
            Op::Stage(_) | Op::StageAll => "Staging…",
            Op::Unstage(_) | Op::UnstageAll => "Unstaging…",
            Op::Discard(_) | Op::Delete(_) => "Discarding…",
            Op::Commit { .. } => "Committing…",
            Op::Sync => "Syncing…",
            Op::Publish { .. } => "Publishing…",
        }
    }
}

/// `git` run in `repo`, never asking for anything on a terminal.
fn git(repo: &Path) -> Command {
    run_in(crate::platform::command("git"), repo)
}

/// The git a terminal would run, with the variables it would have. Commits
/// and pushes run the person's hooks and credential helpers, which need
/// their tools, and an app started from the Dock has few on its `PATH`.
fn terminal_git(repo: &Path) -> Command {
    // Tests never start the person's shell.
    #[cfg(not(test))]
    {
        if let Some(launch) = crate::agent::process::locate("git") {
            let mut command = crate::platform::command(&launch.program);
            command.envs(launch.env);
            return run_in(command, repo);
        }
    }
    git(repo)
}

fn run_in(mut command: Command, repo: &Path) -> Command {
    command
        .arg("-C")
        .arg(repo)
        .args(["-c", "core.quotepath=off"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// Runs `git args` in `repo`, handing it `input`. Gives back what it
/// printed, or else what it said went wrong.
fn run(repo: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
    finish(git(repo), args, input)
}

/// `run`, for the commands that run hooks or ask for credentials.
fn run_with_hooks(repo: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
    finish(terminal_git(repo), args, input)
}

fn finish(mut command: Command, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
    command.args(args);
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "Git is not installed.".to_string()
        } else {
            format!("Could not run git: {error}")
        }
    })?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        // Git reads all of it before it writes much, so this cannot jam.
        let _ = stdin.write_all(input);
    }
    let output = child
        .wait_with_output()
        .map_err(|error| format!("Could not run git: {error}"))?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    Err(failure(&output.stderr, &output.stdout, args))
}

/// What a failed git command said, shortened to its point.
fn failure(stderr: &[u8], stdout: &[u8], args: &[&str]) -> String {
    let said = |bytes: &[u8]| {
        String::from_utf8_lossy(bytes)
            .lines()
            .map(|line| line.trim_end())
            .filter(|line| !line.trim().is_empty() && !line.starts_with("hint:"))
            .map(|line| line.strip_prefix("fatal: ").unwrap_or(line))
            .map(|line| line.strip_prefix("error: ").unwrap_or(line))
            .take(8)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut message = said(stderr);
    if message.is_empty() {
        // A hook may say why it stopped a commit on its standard output.
        message = said(stdout);
    }
    if message.is_empty() {
        message = format!("git {} failed.", args.first().copied().unwrap_or(""));
    }
    message
}

/// Paths for git to read from its input, each ended by a NUL, so that any
/// number of them, with any characters, fit.
fn path_list<'a>(paths: impl IntoIterator<Item = &'a String>) -> Vec<u8> {
    let mut list = Vec::new();
    for path in paths {
        list.extend_from_slice(path.trim_end_matches('/').as_bytes());
        list.push(0);
    }
    list
}

/// Runs `git command` on the paths in `list`, as written rather than as
/// patterns: `[id].tsx` is that file, not `i.tsx` or `d.tsx`.
fn run_on_paths(repo: &Path, command: &[&str], list: &[u8]) -> Result<Vec<u8>, String> {
    // Given no paths, git would take the command to be for every file.
    if list.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = vec!["--literal-pathspecs"];
    args.extend_from_slice(command);
    args.extend(["--pathspec-from-file=-", "--pathspec-file-nul"]);
    run(repo, &args, Some(list))
}

/// The top folder of the repository `folder` is in, or why there is none.
/// It is reached from `folder`, so a folder opened through a link keeps
/// its paths.
pub fn repository(folder: &Path) -> Result<PathBuf, String> {
    let output = run(folder, &["rev-parse", "--show-cdup"], None)?;
    let up = String::from_utf8_lossy(&output);
    let mut top = folder.to_path_buf();
    for part in Path::new(up.trim_end_matches(['\n', '\r'])).components() {
        match part {
            std::path::Component::ParentDir => {
                top.pop();
            }
            std::path::Component::Normal(name) => top.push(name),
            _ => {}
        }
    }
    Ok(top)
}

/// Where the repository stands now.
pub fn status(repo: &Path) -> Result<Status, String> {
    let mut command = git(repo);
    command
        .args([
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ])
        // Never contend with an agent's own git commands for the index lock.
        .env("GIT_OPTIONAL_LOCKS", "0");
    let output = command.output().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "Git is not installed.".to_string()
        } else {
            format!("Could not run git: {error}")
        }
    })?;
    if !output.status.success() {
        return Err(failure(&output.stderr, &output.stdout, &["status"]));
    }
    Ok(parse_status(&output.stdout))
}

/// The remote a new branch is published to: `origin` when there is one,
/// or else the only one. `None` when there is none to choose.
pub fn publish_remote(repo: &Path) -> Option<String> {
    let output = run(repo, &["remote"], None).ok()?;
    let remotes: Vec<String> = String::from_utf8_lossy(&output)
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect();
    if remotes.iter().any(|name| name == "origin") {
        return Some("origin".into());
    }
    (remotes.len() == 1).then(|| remotes[0].clone())
}

/// Does `op` to the repository at `repo`, which stands as `status` says.
pub fn perform(repo: &Path, op: &Op, status: &Status) -> Result<(), String> {
    match op {
        Op::Stage(paths) => {
            run_on_paths(repo, &["add", "-A"], &path_list(paths))?;
        }
        Op::StageAll => {
            run(repo, &["add", "-A"], None)?;
        }
        // Before the first commit this empties the index of them, as
        // there is nothing to put back.
        Op::Unstage(paths) => {
            run_on_paths(repo, &["reset", "-q"], &path_list(paths))?;
        }
        Op::UnstageAll => {
            run(repo, &["reset", "-q"], None)?;
        }
        Op::Discard(paths) => {
            run_on_paths(repo, &["restore", "--worktree"], &path_list(paths))?;
        }
        Op::Delete(paths) => {
            for path in paths {
                // Folders git lists whole are left alone: one may be a
                // whole repository of its own.
                if path.ends_with('/') || path.split('/').any(|part| part == "..") {
                    continue;
                }
                let file = repo.join(path);
                if file.is_dir() {
                    continue;
                }
                std::fs::remove_file(&file)
                    .map_err(|error| format!("Could not delete {path}: {error}"))?;
            }
        }
        Op::Commit { message, all } => {
            if *all {
                run(repo, &["add", "-A"], None)?;
            }
            // Taken as written, but for blank lines and spaces at the ends:
            // a line starting with `#` stays.
            run_with_hooks(
                repo,
                &["commit", "--quiet", "--file=-"],
                Some(message.as_bytes()),
            )?;
        }
        Op::Sync => {
            if status.upstream.is_none() {
                return Err("This branch has no upstream branch to sync with.".into());
            }
            // Only ever a fast-forward: a branch that has gone its own way
            // is for the person to merge or rebase, not for a button.
            run_with_hooks(repo, &["pull", "--no-rebase", "--ff-only", "--quiet"], None)?;
            run_with_hooks(repo, &["push", "--quiet"], None)?;
        }
        Op::Publish { remote, branch } => {
            run_with_hooks(
                repo,
                &["push", "--quiet", "--set-upstream", remote, branch],
                None,
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, change: Change) -> FileChange {
        FileChange {
            path: path.into(),
            from: None,
            change,
        }
    }

    #[test]
    fn reads_branch_and_changes() {
        let output = [
            "# branch.oid 0123456789abcdef0123456789abcdef01234567",
            "# branch.head main",
            "# branch.upstream origin/main",
            "# branch.ab +2 -1",
            "1 M. N... 100644 100644 100644 aaaaaaa bbbbbbb src/lib.rs",
            "1 .M N... 100644 100644 100644 aaaaaaa aaaaaaa src/file with spaces.rs",
            "1 MD N... 100644 100644 000000 aaaaaaa bbbbbbb gone.txt",
            "2 R. N... 100644 100644 100644 aaaaaaa aaaaaaa R100 docs/new name.md",
            "docs/old name.md",
            "u UU N... 100644 100644 100644 100644 aaaaaaa bbbbbbb ccccccc both.rs",
            "? a new file.txt",
            "! ignored.log",
            "",
        ]
        .join("\0");
        let status = parse_status(output.as_bytes());
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!(status.commit.as_deref(), Some("0123456"));
        assert_eq!(status.upstream.as_deref(), Some("origin/main"));
        assert_eq!((status.ahead, status.behind), (2, 1));
        assert_eq!(
            status.staged,
            [
                FileChange {
                    path: "docs/new name.md".into(),
                    from: Some("docs/old name.md".into()),
                    change: Change::Renamed,
                },
                change("gone.txt", Change::Modified),
                change("src/lib.rs", Change::Modified),
            ]
        );
        assert_eq!(
            status.unstaged,
            [
                change("a new file.txt", Change::Untracked),
                change("gone.txt", Change::Deleted),
                change("src/file with spaces.rs", Change::Modified),
            ]
        );
        assert_eq!(status.conflicts, [change("both.rs", Change::Conflicted)]);
        assert_eq!(status.more, 0);
        assert!(!status.is_clean());
    }

    #[test]
    fn reads_a_detached_head_and_a_repository_with_no_commits() {
        let detached = parse_status(b"# branch.oid 89abcdef01\0# branch.head (detached)\0");
        assert_eq!(detached.branch, None);
        assert_eq!(detached.commit.as_deref(), Some("89abcde"));
        assert!(detached.is_clean());
        let unborn = parse_status(b"# branch.oid (initial)\0# branch.head main\0? a\0");
        assert!(unborn.is_unborn());
        assert_eq!(unborn.branch.as_deref(), Some("main"));
        assert_eq!(unborn.upstream, None);
        assert_eq!(unborn.unstaged, [change("a", Change::Untracked)]);
    }

    #[test]
    fn a_long_list_stops_and_counts_the_rest() {
        let mut output = String::from("# branch.oid (initial)\0# branch.head main\0");
        for index in 0..MAX_FILES + 7 {
            output.push_str(&format!("? file{index}\0"));
        }
        let status = parse_status(output.as_bytes());
        assert_eq!(status.unstaged.len(), MAX_FILES);
        assert_eq!(status.more, 7);
        assert!(!status.is_clean());
    }

    /// A repository of its own in the temporary folder, emptied when done.
    struct Repo(PathBuf);

    impl Repo {
        fn new(name: &str) -> Repo {
            let dir =
                std::env::temp_dir().join(format!("nexus-git-panel-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let repo = Repo(dir);
            repo.git(&["init", "-q", "-b", "main"]);
            repo.git(&["config", "user.name", "t"]);
            repo.git(&["config", "user.email", "t@example.com"]);
            repo.git(&["config", "commit.gpgsign", "false"]);
            // Windows' git may turn line ends into CRLF on the way out.
            repo.git(&["config", "core.autocrlf", "false"]);
            repo
        }

        fn git(&self, args: &[&str]) -> String {
            let output = Command::new("git")
                .arg("-C")
                .arg(&self.0)
                .args(args)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {:?}", output);
            String::from_utf8_lossy(&output.stdout).into_owned()
        }

        fn write(&self, path: &str, text: &str) {
            let file = self.0.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }

        fn read(&self, path: &str) -> Option<String> {
            std::fs::read_to_string(self.0.join(path)).ok()
        }

        fn status(&self) -> Status {
            status(&self.0).unwrap()
        }

        fn perform(&self, op: Op) -> Result<(), String> {
            perform(&self.0, &op, &self.status())
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn paths(list: &[FileChange]) -> Vec<&str> {
        list.iter().map(|change| change.path.as_str()).collect()
    }

    #[test]
    fn stages_unstages_and_commits_in_a_real_repository() {
        let repo = Repo::new("commit");
        let top = repository(&repo.0).unwrap();
        assert_eq!(top.canonicalize().unwrap(), repo.0.canonicalize().unwrap());
        // Before the first commit.
        repo.write("a.txt", "one\n");
        repo.write("dir/[odd] name.txt", "odd\n");
        let status = repo.status();
        assert!(status.is_unborn());
        assert_eq!(paths(&status.unstaged), ["a.txt", "dir/[odd] name.txt"]);
        repo.perform(Op::Stage(vec!["dir/[odd] name.txt".into()]))
            .unwrap();
        let status = repo.status();
        assert_eq!(paths(&status.staged), ["dir/[odd] name.txt"]);
        assert_eq!(paths(&status.unstaged), ["a.txt"]);
        repo.perform(Op::Unstage(vec!["dir/[odd] name.txt".into()]))
            .unwrap();
        assert!(repo.status().staged.is_empty());
        repo.perform(Op::Commit {
            message: "First\n\nAll of it.".into(),
            all: true,
        })
        .unwrap();
        let status = repo.status();
        assert!(status.is_clean(), "{status:?}");
        assert!(!status.is_unborn());
        assert_eq!(
            repo.git(&["log", "--format=%B", "-1"]).trim(),
            "First\n\nAll of it."
        );

        // Staging some files and committing only those.
        repo.write("a.txt", "two\n");
        repo.write("b.txt", "new\n");
        repo.perform(Op::Stage(vec!["b.txt".into()])).unwrap();
        repo.perform(Op::Commit {
            message: "Add b".into(),
            all: false,
        })
        .unwrap();
        let status = repo.status();
        assert!(status.staged.is_empty());
        assert_eq!(status.unstaged, [change("a.txt", Change::Modified)]);

        // Staging everything, then taking it back out.
        repo.write("c.txt", "c\n");
        repo.perform(Op::StageAll).unwrap();
        assert_eq!(paths(&repo.status().staged), ["a.txt", "c.txt"]);
        repo.perform(Op::UnstageAll).unwrap();
        let status = repo.status();
        assert!(status.staged.is_empty());
        assert_eq!(paths(&status.unstaged), ["a.txt", "c.txt"]);

        // An empty message is refused, and nothing is lost.
        repo.perform(Op::Stage(vec!["a.txt".into()])).unwrap();
        let error = repo
            .perform(Op::Commit {
                message: "  \n".into(),
                all: false,
            })
            .unwrap_err();
        assert!(!error.is_empty());
        assert_eq!(paths(&repo.status().staged), ["a.txt"]);
    }

    #[test]
    fn discards_tracked_changes_and_deletes_only_untracked_files() {
        let repo = Repo::new("discard");
        repo.write("keep.txt", "committed\n");
        repo.write("staged.txt", "committed\n");
        repo.perform(Op::Commit {
            message: "Base".into(),
            all: true,
        })
        .unwrap();
        repo.write("keep.txt", "edited\n");
        // A staged change survives discarding the edit made after it.
        repo.write("staged.txt", "staged\n");
        repo.perform(Op::Stage(vec!["staged.txt".into()])).unwrap();
        repo.write("staged.txt", "staged, then edited\n");
        repo.write("new.txt", "new\n");
        std::fs::create_dir_all(repo.0.join("inner")).unwrap();
        repo.perform(Op::Discard(vec!["keep.txt".into(), "staged.txt".into()]))
            .unwrap();
        assert_eq!(repo.read("keep.txt").as_deref(), Some("committed\n"));
        assert_eq!(repo.read("staged.txt").as_deref(), Some("staged\n"));
        repo.perform(Op::Delete(vec![
            "new.txt".into(),
            "inner/".into(),
            "../outside.txt".into(),
        ]))
        .unwrap();
        assert_eq!(repo.read("new.txt"), None);
        assert!(repo.0.join("inner").is_dir());
        let status = repo.status();
        assert_eq!(paths(&status.staged), ["staged.txt"]);
        assert!(status.unstaged.is_empty(), "{status:?}");
    }

    #[test]
    fn a_conflict_is_listed_and_resolved_only_when_staged_by_name() {
        let repo = Repo::new("conflict");
        repo.write("a.txt", "base\n");
        repo.perform(Op::Commit {
            message: "Base".into(),
            all: true,
        })
        .unwrap();
        repo.git(&["checkout", "-q", "-b", "side"]);
        repo.write("a.txt", "side\n");
        repo.git(&["commit", "-q", "-am", "Side"]);
        repo.git(&["checkout", "-q", "main"]);
        repo.write("a.txt", "main\n");
        repo.git(&["commit", "-q", "-am", "Main"]);
        let merge = Command::new("git")
            .arg("-C")
            .arg(&repo.0)
            .args(["merge", "-q", "side"])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            !merge.status.success(),
            "the merge should stop on a conflict"
        );
        repo.write("new.txt", "new\n");
        let status = repo.status();
        assert_eq!(paths(&status.conflicts), ["a.txt"]);
        assert_eq!(paths(&status.unstaged), ["new.txt"]);
        assert!(status.staged.is_empty(), "{status:?}");
        // No paths is no files, not all of them.
        repo.perform(Op::Stage(Vec::new())).unwrap();
        repo.perform(Op::Discard(Vec::new())).unwrap();
        repo.perform(Op::Unstage(Vec::new())).unwrap();
        assert_eq!(repo.status(), status);
        repo.perform(Op::Stage(vec!["a.txt".into()])).unwrap();
        let status = repo.status();
        assert!(status.conflicts.is_empty(), "{status:?}");
        assert_eq!(paths(&status.staged), ["a.txt"]);
    }

    #[test]
    fn renames_unstage_whole_and_publish_and_sync_with_a_remote() {
        let remote = Repo::new("remote");
        remote.git(&["config", "receive.denyCurrentBranch", "updateInstead"]);
        remote.write("old.txt", "text\n");
        remote
            .perform(Op::Commit {
                message: "Base".into(),
                all: true,
            })
            .unwrap();
        let clone_dir =
            std::env::temp_dir().join(format!("nexus-git-panel-clone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&clone_dir);
        let output = Command::new("git")
            .args(["clone", "-q", "-c", "core.autocrlf=false"])
            .arg(&remote.0)
            .arg(&clone_dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let clone = Repo(clone_dir);
        clone.git(&["config", "user.name", "t"]);
        clone.git(&["config", "user.email", "t@example.com"]);
        clone.git(&["config", "commit.gpgsign", "false"]);

        // A staged rename lists where it came from, and unstaging it takes
        // back both sides.
        clone.git(&["mv", "old.txt", "new.txt"]);
        let status = clone.status();
        assert_eq!(status.upstream.as_deref(), Some("origin/main"));
        assert_eq!(
            status.staged,
            [FileChange {
                path: "new.txt".into(),
                from: Some("old.txt".into()),
                change: Change::Renamed,
            }]
        );
        clone
            .perform(Op::Unstage(vec!["new.txt".into(), "old.txt".into()]))
            .unwrap();
        let status = clone.status();
        assert!(status.staged.is_empty(), "{status:?}");
        assert_eq!(
            status.unstaged,
            [
                change("new.txt", Change::Untracked),
                change("old.txt", Change::Deleted),
            ]
        );

        // Commit and sync: the remote's new commit comes in, ours goes out.
        clone
            .perform(Op::Commit {
                message: "Rename".into(),
                all: true,
            })
            .unwrap();
        remote.write("other.txt", "theirs\n");
        remote
            .perform(Op::Commit {
                message: "Theirs".into(),
                all: true,
            })
            .unwrap();
        clone.git(&["fetch", "-q"]);
        let status = clone.status();
        assert_eq!((status.ahead, status.behind), (1, 1));
        // Gone separate ways: a fast-forward is refused, and said why.
        assert!(clone.perform(Op::Sync).is_err());
        clone.git(&["pull", "-q", "--rebase"]);
        assert_eq!((clone.status().ahead, clone.status().behind), (1, 0));
        clone.perform(Op::Sync).unwrap();
        let status = clone.status();
        assert_eq!((status.ahead, status.behind), (0, 0));
        assert_eq!(remote.read("new.txt").as_deref(), Some("text\n"));

        // A new branch has no upstream until it is published.
        clone.git(&["checkout", "-q", "-b", "feature"]);
        let status = clone.status();
        assert_eq!(status.upstream, None);
        assert!(clone.perform(Op::Sync).is_err());
        assert_eq!(publish_remote(&clone.0).as_deref(), Some("origin"));
        clone
            .perform(Op::Publish {
                remote: "origin".into(),
                branch: "feature".into(),
            })
            .unwrap();
        assert_eq!(clone.status().upstream.as_deref(), Some("origin/feature"));
    }

    #[test]
    fn a_folder_outside_any_repository_says_so() {
        let dir = std::env::temp_dir().join(format!("nexus-git-none-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // The temporary folder itself is in no repository here; if it ever
        // is, there is nothing to check.
        if Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .is_ok_and(|output| !output.status.success())
        {
            assert!(repository(&dir).is_err());
            assert!(status(&dir).is_err());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
