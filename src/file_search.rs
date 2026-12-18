//! Finds files in a folder by name, and lines in them by what they say.

use std::collections::HashMap;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::SystemTime;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

use crate::find::Matcher;
use crate::platform;

/// Folders a search never looks inside when git cannot say what to skip.
const SKIPPED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    "__pycache__",
    "vendor",
    ".venv",
    "venv",
    ".next",
    ".cache",
    ".idea",
    ".gradle",
];
const MAX_FILES: usize = 200_000;
/// Bigger files are data more often than something to read.
const MAX_TEXT_BYTES: u64 = 1024 * 1024;
const MAX_LINES_PER_FILE: usize = 1_000;
pub const MAX_LINES: usize = 10_000;
const MAX_LINE_CHARS: usize = 200;
/// Shorter text matches nearly every file.
pub const MIN_TEXT_QUERY: usize = 2;

/// A file a search can find.
#[derive(Clone, Debug, PartialEq)]
pub struct Indexed {
    pub path: PathBuf,
    /// The path within the folder, with `/` between its parts.
    pub relative: String,
    lower: String,
    /// Where the file's own name starts in `relative`.
    name_start: usize,
}

impl Indexed {
    pub fn new(root: &Path, relative: &str) -> Self {
        let relative = relative.replace('\\', "/");
        Indexed {
            path: root.join(&relative),
            lower: relative.to_lowercase(),
            name_start: relative.rfind('/').map_or(0, |slash| slash + 1),
            relative,
        }
    }

    pub fn name(&self) -> &str {
        &self.relative[self.name_start..]
    }

    /// The folder the file is in, relative to the root; empty at the top.
    pub fn folder(&self) -> &str {
        self.relative[..self.name_start].trim_end_matches('/')
    }
}

/// Every file under `root` worth searching, in path order. Blocking.
pub fn list_files(root: &Path) -> Vec<Indexed> {
    let mut relative = git_files(root).unwrap_or_else(|| walked_files(root));
    relative.truncate(MAX_FILES);
    relative.sort_unstable();
    relative
        .iter()
        .map(|relative| Indexed::new(root, relative))
        .collect()
}

/// What git tracks or would track: everything it has not been told to ignore.
fn git_files(root: &Path) -> Option<Vec<String>> {
    let output = platform::command("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let mut files: Vec<String> = output
        .stdout
        .split(|&byte| byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect();
    // A file can be listed twice while a merge is under way.
    files.sort_unstable();
    files.dedup();
    Some(files)
}

fn walked_files(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if out.len() >= MAX_FILES {
                return;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let relative = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if kind.is_dir() {
                if !SKIPPED_DIRS.contains(&name.as_str()) {
                    walk(&entry.path(), &relative, out);
                }
            } else if kind.is_file() && name != ".DS_Store" {
                out.push(relative);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, "", &mut out);
    out
}

/// The files in a list by their own names, to find one from the end of
/// its path: a chat may name `main.rs`, or `src/main.rs`, leaving out the
/// folders above.
#[derive(Debug, Default)]
pub struct Names(HashMap<String, Vec<usize>>);

impl Names {
    pub fn new(files: &[Indexed]) -> Self {
        let mut names: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, file) in files.iter().enumerate() {
            names.entry(file.name().to_string()).or_default().push(index);
        }
        Names(names)
    }

    /// The file that `tail` names, as an index into `files`, the list the
    /// names were taken from: the one whose path ends with it, in whole
    /// parts, or of several that do, the one in a folder in `near`.
    pub fn find(&self, files: &[Indexed], tail: &str, near: &[PathBuf]) -> Option<usize> {
        let tail = if cfg!(windows) {
            tail.replace('\\', "/")
        } else {
            tail.to_string()
        };
        let name = tail.rsplit('/').next().unwrap_or(&tail);
        let ends = |file: &&usize| {
            let relative = &files[**file].relative;
            relative
                .strip_suffix(tail.as_str())
                .is_some_and(|above| above.is_empty() || above.ends_with('/'))
        };
        let hits: Vec<usize> = self.0.get(name)?.iter().filter(ends).copied().collect();
        if let [only] = hits[..] {
            return Some(only);
        }
        let mut beside = hits.into_iter().filter(|&index| {
            files[index]
                .path
                .parent()
                .is_some_and(|folder| near.iter().any(|near| near == folder))
        });
        let first = beside.next()?;
        beside.next().is_none().then_some(first)
    }
}

/// The files whose paths hold every word of `query`, best first: a match in
/// the file's own name beats one in its folders, and shorter paths lead.
pub fn name_matches(files: &[Indexed], query: &str, limit: usize) -> Vec<usize> {
    name_matches_where(files, query, limit, |_| true)
}

/// As [`name_matches`], among only the files `keep` lets through.
pub fn name_matches_where(
    files: &[Indexed],
    query: &str,
    limit: usize,
    keep: impl Fn(&Indexed) -> bool,
) -> Vec<usize> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(u8, usize, usize)> = files
        .iter()
        .enumerate()
        .filter(|(_, file)| words.iter().all(|word| file.lower.contains(word)) && keep(file))
        .map(|(index, file)| {
            let name = &file.lower[file.name_start..];
            let rank = if name.starts_with(words[0]) {
                0
            } else if words.iter().all(|word| name.contains(word)) {
                1
            } else {
                2
            };
            (rank, file.relative.len(), index)
        })
        .collect();
    found.sort_unstable();
    found.truncate(limit);
    found.into_iter().map(|(_, _, index)| index).collect()
}

/// A line that holds the text searched for.
#[derive(Clone, Debug, PartialEq)]
pub struct LineHit {
    /// Index of the file among those searched.
    pub file: usize,
    /// Counted from 1.
    pub line: u32,
    /// The line without its indentation, cut if it is long. A cut at its
    /// start is shown with `…`.
    pub text: String,
    /// Where the matches are in `text`, those the cut left in.
    pub found: Vec<Range<usize>>,
    /// How many matches the whole line holds.
    pub count: usize,
}

/// When a file was last written and how big it was then, to tell whether
/// it changed after it was searched.
pub type Stamp = (SystemTime, u64);

fn stamp_of(meta: &fs::Metadata) -> Option<Stamp> {
    Some((meta.modified().ok()?, meta.len()))
}

/// What a search of the files' text found.
#[derive(Debug, Default)]
pub struct TextResults {
    /// In file order, and in line order within each file.
    pub lines: Vec<LineHit>,
    /// How each file with lines found was when it was read.
    pub stamps: HashMap<usize, Stamp>,
    /// There was more to find than is listed.
    pub capped: bool,
}

/// Where the shown part of a long line starts, so that its first match
/// is in view: lines shown in the sidebar are cut after `MAX_LINE_CHARS`.
fn shown_start(line: &str, first: usize) -> usize {
    // Some of what comes before the match stays, to read it by.
    const BEFORE: usize = 30;
    let chars_before = line[..first].chars().count();
    if chars_before <= BEFORE * 2 {
        return 0;
    }
    line[..first]
        .char_indices()
        .nth(chars_before - BEFORE)
        .map_or(0, |(at, _)| at)
}

/// The lines of `text` that `matcher` matches, for the file at `file`.
fn lines_in(text: &str, matcher: &Matcher, file: usize) -> Vec<LineHit> {
    let mut hits = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let found = matcher.find_in(line);
        let Some(first) = found.first() else {
            continue;
        };
        let indent = line.len() - line.trim_start().len();
        let body = line.trim();
        let first = first.start.saturating_sub(indent).min(body.len());
        let start = shown_start(body, first);
        let rest = &body[start..];
        let cut = rest
            .char_indices()
            .nth(MAX_LINE_CHARS)
            .map_or(rest.len(), |(end, _)| end);
        let prefix = if start > 0 { "…" } else { "" };
        // Where `rest` begins in `line`, and where it is in what is shown.
        let from = indent + start;
        let shown_found = found
            .iter()
            .filter(|range| range.start >= from && range.end <= from + cut)
            .map(|range| {
                range.start - from + prefix.len()..range.end - from + prefix.len()
            })
            .collect();
        hits.push(LineHit {
            file,
            line: number as u32 + 1,
            text: format!("{prefix}{}", &rest[..cut]),
            found: shown_found,
            count: found.len(),
        });
        if hits.len() == MAX_LINES_PER_FILE {
            break;
        }
    }
    hits
}

/// Reads a file that may be searched: text, not too big. `None` for
/// anything else.
fn searchable(path: &Path) -> Option<(String, Stamp)> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_TEXT_BYTES {
        return None;
    }
    let stamp = stamp_of(&meta)?;
    let bytes = fs::read(path).ok()?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    };
    Some((text, stamp))
}

/// The lines in `files` that `matcher` matches, in file order, among the
/// files `filter` lets through. Blocking; `cancel` stops it early.
pub fn text_matches(
    files: &[Indexed],
    matcher: &Matcher,
    filter: &PathFilter,
    cancel: &AtomicBool,
) -> TextResults {
    let found = AtomicUsize::new(0);
    let search_file = |index: usize| -> Option<(Vec<LineHit>, Stamp)> {
        let (text, stamp) = searchable(&files[index].path)?;
        // The whole file at once rules most files out quickly.
        if !matcher.is_match(&text) {
            return None;
        }
        let lines = lines_in(&text, matcher, index);
        (!lines.is_empty()).then_some((lines, stamp))
    };

    let indices: Vec<usize> = (0..files.len())
        .filter(|&index| filter.allows(&files[index].relative))
        .collect();
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    // Small pieces, so the workers finish together and the list stops at
    // the files that come first.
    let chunk = indices.len().div_ceil(workers * 8).max(1);
    let pieces: Vec<&[usize]> = indices.chunks(chunk).collect();
    let next = AtomicUsize::new(0);
    let mut done: Vec<(usize, Vec<(Vec<LineHit>, usize, Stamp)>)> = std::thread::scope(|scope| {
        let (found, search_file, next, pieces) = (&found, &search_file, &next, &pieces);
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(move || {
                    let mut done = Vec::new();
                    loop {
                        let piece = next.fetch_add(1, Ordering::Relaxed);
                        let Some(chunk) = pieces.get(piece) else {
                            break;
                        };
                        let mut hits = Vec::new();
                        for &index in chunk.iter() {
                            // Enough to fill the list: no need to read the rest.
                            if cancel.load(Ordering::Relaxed)
                                || found.load(Ordering::Relaxed) >= MAX_LINES
                            {
                                break;
                            }
                            if let Some((lines, stamp)) = search_file(index) {
                                found.fetch_add(lines.len(), Ordering::Relaxed);
                                hits.push((lines, index, stamp));
                            }
                        }
                        done.push((piece, hits));
                    }
                    done
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap_or_default())
            .collect()
    });
    done.sort_unstable_by_key(|(piece, _)| *piece);

    let mut results = TextResults::default();
    for (lines, index, stamp) in done.into_iter().flat_map(|(_, hits)| hits) {
        results.stamps.insert(index, stamp);
        results.lines.extend(lines);
    }
    results.capped = found.load(Ordering::Relaxed) >= MAX_LINES;
    results.lines.truncate(MAX_LINES);
    if cancel.load(Ordering::Relaxed) {
        return TextResults::default();
    }
    results
}

/// Which files a search covers, from VS Code's "files to include" and
/// "files to exclude": globs split by commas. One with no `/` in it
/// matches at any depth, and a folder matches everything inside it.
#[derive(Debug, Default)]
pub struct PathFilter {
    include: Option<GlobSet>,
    exclude: Option<GlobSet>,
}

/// Splits globs at commas, but not those inside `{a,b}`.
fn split_globs(text: &str) -> Vec<String> {
    let mut globs = Vec::new();
    let mut depth = 0usize;
    let mut current = String::new();
    for c in text.chars() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                globs.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    globs.push(current);
    globs
        .into_iter()
        .map(|glob| glob.trim().to_string())
        .filter(|glob| !glob.is_empty())
        .collect()
}

/// The globs one typed pattern stands for, relative to the folder.
fn expand_glob(pattern: &str) -> Vec<String> {
    let pattern = pattern.replace('\\', "/");
    let pattern = pattern.strip_prefix("./").unwrap_or(&pattern);
    let anchored = pattern.starts_with('/');
    let pattern = pattern.trim_matches('/');
    if pattern.is_empty() {
        return Vec::new();
    }
    let base = if anchored || pattern.contains('/') || pattern.starts_with("**") {
        pattern.to_string()
    } else {
        format!("**/{pattern}")
    };
    if base.ends_with("/**") {
        return vec![base];
    }
    // The file it names, or everything in the folder it names.
    vec![format!("{base}/**"), base]
}

fn glob_set(text: &str) -> Result<Option<GlobSet>, String> {
    let patterns = split_globs(text);
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut set = GlobSetBuilder::new();
    for pattern in &patterns {
        for glob in expand_glob(pattern) {
            let glob = GlobBuilder::new(&glob)
                .literal_separator(true)
                .case_insensitive(cfg!(any(target_os = "macos", windows)))
                .build()
                .map_err(|_| format!("Invalid pattern: {pattern}"))?;
            set.add(glob);
        }
    }
    set.build()
        .map(Some)
        .map_err(|_| "Invalid pattern".to_string())
}

impl PathFilter {
    /// What is wrong with one of the patterns, if any is.
    pub fn new(include: &str, exclude: &str) -> Result<Self, String> {
        Ok(PathFilter {
            include: glob_set(include)?,
            exclude: glob_set(exclude)?,
        })
    }

    /// Whether the file at `relative`, with `/` between its parts, is
    /// searched.
    pub fn allows(&self, relative: &str) -> bool {
        self.include
            .as_ref()
            .is_none_or(|include| include.is_match(relative))
            && !self
                .exclude
                .as_ref()
                .is_some_and(|exclude| exclude.is_match(relative))
    }
}

/// Why a file's matches were not replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unreplaced {
    /// It was written to after it was searched.
    Changed,
    /// It cannot be read, is not text, or cannot be written.
    Unreadable,
}

/// `text` with the matches on the lines numbered in `lines` (from 1; all
/// of them when `None`) replaced, its line breaks kept. A line that no
/// longer matches is left as it is. Also says how many were replaced.
pub fn replaced_text(
    text: &str,
    matcher: &Matcher,
    with: &str,
    lines: Option<&[u32]>,
) -> (String, usize) {
    let line_break = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(text.len());
    let mut count = 0;
    for (number, piece) in text.split_inclusive('\n').enumerate() {
        let wanted = lines.is_none_or(|lines| lines.contains(&(number as u32 + 1)));
        let body = piece.strip_suffix('\n').unwrap_or(piece);
        let body = body.strip_suffix('\r').unwrap_or(body);
        let found = if wanted { matcher.find_in(body) } else { Vec::new() };
        if found.is_empty() {
            out.push_str(piece);
            continue;
        }
        let mut at = 0;
        for range in found {
            out.push_str(&body[at..range.start]);
            let replacement = matcher.replacement(&body[range.clone()], with);
            if line_break == "\r\n" {
                out.push_str(&replacement.replace("\r\n", "\n").replace('\n', "\r\n"));
            } else {
                out.push_str(&replacement);
            }
            at = range.end;
            count += 1;
        }
        out.push_str(&piece[at..]);
    }
    (out, count)
}

/// Replaces the matches in the file at `path`, as [`replaced_text`]
/// does, unless the file changed since `stamp`. Gives back how many
/// were replaced. Blocking.
pub fn replace_in_file(
    path: &Path,
    matcher: &Matcher,
    with: &str,
    lines: Option<&[u32]>,
    stamp: Option<Stamp>,
) -> Result<usize, Unreplaced> {
    let meta = fs::metadata(path).map_err(|_| Unreplaced::Unreadable)?;
    if meta.len() > MAX_TEXT_BYTES || !meta.is_file() {
        return Err(Unreplaced::Unreadable);
    }
    if stamp.is_some_and(|stamp| stamp_of(&meta) != Some(stamp)) {
        return Err(Unreplaced::Changed);
    }
    let bytes = fs::read(path).map_err(|_| Unreplaced::Unreadable)?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return Err(Unreplaced::Unreadable);
    }
    // Text that is not UTF-8 would be spoiled by writing it back.
    let text = String::from_utf8(bytes).map_err(|_| Unreplaced::Unreadable)?;
    let (out, count) = replaced_text(&text, matcher, with, lines);
    if count == 0 || out == text {
        return Ok(0);
    }
    fs::write(path, out).map_err(|_| Unreplaced::Unreadable)?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::FindOptions;
    use std::collections::HashSet;

    fn files(paths: &[&str]) -> Vec<Indexed> {
        paths
            .iter()
            .map(|path| Indexed::new(Path::new("/work"), path))
            .collect()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nexus-file-search-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_file_is_found_from_the_end_of_its_path() {
        let files = files(&[
            "README.md",
            "docs/README.md",
            "services/api/src/tasks/prompt.ts",
            "services/api/src/tasks/source-processing.ts",
            "services/web/src/tasks/prompt.ts",
            "services/web/src/my-tasks/source.ts",
        ]);
        let names = Names::new(&files);
        let found = |tail: &str, near: &[&str]| {
            let near: Vec<PathBuf> = near.iter().map(PathBuf::from).collect();
            names
                .find(&files, tail, &near)
                .map(|index| files[index].relative.as_str())
        };
        assert_eq!(
            found("source-processing.ts", &[]),
            Some("services/api/src/tasks/source-processing.ts")
        );
        assert_eq!(
            found("web/src/tasks/prompt.ts", &[]),
            Some("services/web/src/tasks/prompt.ts")
        );
        // Whole parts only: `tasks/source.ts` is not `my-tasks/source.ts`.
        assert_eq!(found("tasks/source.ts", &[]), None);
        assert_eq!(found("missing.ts", &[]), None);
        // Several end alike: the one beside a file named nearby, if any.
        assert_eq!(found("prompt.ts", &[]), None);
        assert_eq!(
            found("prompt.ts", &["/work/services/api/src/tasks"]),
            Some("services/api/src/tasks/prompt.ts")
        );
        assert_eq!(found("src/tasks/prompt.ts", &["/work/elsewhere"]), None);
        // The whole path is a tail of itself.
        assert_eq!(found("docs/README.md", &[]), Some("docs/README.md"));
    }

    #[test]
    fn paths_split_into_folder_and_name() {
        let file = Indexed::new(Path::new("/work"), r"src\terminal\mod.rs");
        assert_eq!(file.relative, "src/terminal/mod.rs");
        assert_eq!(file.name(), "mod.rs");
        assert_eq!(file.folder(), "src/terminal");
        assert_eq!(file.path, PathBuf::from("/work/src/terminal/mod.rs"));
        let top = Indexed::new(Path::new("/work"), "README.md");
        assert_eq!((top.name(), top.folder()), ("README.md", ""));
    }

    #[test]
    fn names_rank_above_folders_and_short_paths_lead() {
        let files = files(&[
            "docs/main/notes.txt",
            "src/domain.rs",
            "src/main.rs",
            "src/bin/main_helper.rs",
            "README.md",
        ]);
        let found = |query: &str| -> Vec<&str> {
            name_matches(&files, query, 10)
                .into_iter()
                .map(|index| files[index].relative.as_str())
                .collect()
        };
        assert_eq!(
            found("main"),
            vec![
                "src/main.rs",
                "src/bin/main_helper.rs",
                "src/domain.rs",
                "docs/main/notes.txt"
            ]
        );
        // Every word must be somewhere in the path, in any order and case.
        assert_eq!(
            found("RS src main"),
            vec!["src/main.rs", "src/domain.rs", "src/bin/main_helper.rs"]
        );
        assert_eq!(found("docs/main"), vec!["docs/main/notes.txt"]);
        assert!(found("missing").is_empty());
        assert!(found("   ").is_empty());
        assert_eq!(name_matches(&files, "main", 2).len(), 2);
    }

    fn matcher(query: &str, options: FindOptions) -> Matcher {
        Matcher::new(query, options).unwrap().unwrap()
    }

    fn plain(query: &str) -> Matcher {
        matcher(query, FindOptions::default())
    }

    #[test]
    fn lines_keep_their_number_and_where_every_match_is() {
        let text = "fn main() {\n    let Cursor = cursor();\n}\n";
        assert_eq!(
            lines_in(text, &plain("cursor"), 7),
            vec![LineHit {
                file: 7,
                line: 2,
                text: "let Cursor = cursor();".into(),
                found: vec![4..10, 13..19],
                count: 2,
            }]
        );
        // A capital letter makes the search exact.
        assert!(lines_in(text, &plain("CURSOR"), 0).is_empty());
        assert_eq!(lines_in(text, &plain("Cursor"), 0)[0].found, vec![4..10]);
        let exact = FindOptions {
            match_case: true,
            ..FindOptions::default()
        };
        assert_eq!(lines_in(text, &matcher("cursor", exact), 0)[0].found, vec![13..19]);

        let many = "hit\n".repeat(MAX_LINES_PER_FILE + 5);
        assert_eq!(lines_in(&many, &plain("hit"), 0).len(), MAX_LINES_PER_FILE);
    }

    #[test]
    fn a_match_far_along_a_long_line_is_brought_into_view() {
        let long = format!("{}needle{}", "x".repeat(300), "y".repeat(300));
        let hit = &lines_in(&long, &plain("needle"), 0)[0];
        assert!(hit.text.starts_with('…'));
        assert_eq!(hit.found.len(), 1);
        assert_eq!(&hit.text[hit.found[0].clone()], "needle");
        assert!(hit.text.chars().count() <= MAX_LINE_CHARS + 1);

        // Matches the cut leaves out still count.
        let spread = format!("needle{}needle", "x".repeat(MAX_LINE_CHARS + 20));
        let hit = &lines_in(&spread, &plain("needle"), 0)[0];
        assert_eq!((hit.found.len(), hit.count), (1, 2));
        assert_eq!(hit.found[0], 0..6);

        // Near the start, nothing is cut away before it.
        assert_eq!(shown_start("a short line", 2), 0);
    }

    #[test]
    fn text_is_found_across_files_and_binaries_are_skipped() {
        let dir = scratch("text");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/a.rs"), "let pointer = 1;\n// Pointer overlay\n").unwrap();
        fs::write(dir.join("notes.txt"), "nothing here\npointers\n").unwrap();
        fs::write(dir.join("blob.bin"), b"pointer\0\x01\x02").unwrap();
        let files: Vec<Indexed> = ["blob.bin", "notes.txt", "src/a.rs", "gone.txt"]
            .iter()
            .map(|path| Indexed::new(&dir, path))
            .collect();
        let cancel = AtomicBool::new(false);
        let all = PathFilter::default();

        let found = text_matches(&files, &plain("pointer"), &all, &cancel);
        assert_eq!(
            found.lines.iter().map(|hit| (hit.file, hit.line)).collect::<Vec<_>>(),
            vec![(1, 2), (2, 1), (2, 2)]
        );
        assert_eq!(found.stamps.keys().copied().collect::<HashSet<_>>(), HashSet::from([1, 2]));
        assert!(!found.capped);
        assert_eq!(text_matches(&files, &plain("Pointer"), &all, &cancel).lines.len(), 1);
        let word = FindOptions {
            whole_word: true,
            ..FindOptions::default()
        };
        assert_eq!(
            text_matches(&files, &matcher("pointer", word), &all, &cancel).lines.len(),
            2
        );
        let regex = FindOptions {
            regex: true,
            ..FindOptions::default()
        };
        assert_eq!(
            text_matches(&files, &matcher(r"^let \w+", regex), &all, &cancel).lines.len(),
            1
        );
        let only_src = PathFilter::new("src", "").unwrap();
        assert_eq!(
            text_matches(&files, &plain("pointer"), &only_src, &cancel).lines.len(),
            2
        );
        let no_rust = PathFilter::new("", "*.rs").unwrap();
        assert_eq!(
            text_matches(&files, &plain("pointer"), &no_rust, &cancel).lines.len(),
            1
        );
        cancel.store(true, Ordering::Relaxed);
        assert!(text_matches(&files, &plain("pointer"), &all, &cancel).lines.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn include_and_exclude_globs_read_as_in_vs_code() {
        let allows = |include: &str, exclude: &str, path: &str| {
            PathFilter::new(include, exclude).unwrap().allows(path)
        };
        // Nothing typed lets everything through.
        assert!(allows("", "", "src/main.rs"));
        assert!(PathFilter::new(" , ", " ").unwrap().allows("any/thing.rs"));
        // A pattern with no slash matches at any depth.
        assert!(allows("*.rs", "", "src/agent/view.rs"));
        assert!(allows("*.rs", "", "main.rs"));
        assert!(!allows("*.rs", "", "README.md"));
        // A folder, by name or by path, holds everything inside it.
        assert!(allows("agent", "", "src/agent/view.rs"));
        assert!(allows("src/agent", "", "src/agent/view.rs"));
        assert!(allows("./src/agent/", "", "src/agent/view.rs"));
        assert!(!allows("src/agent", "", "lib/src/agent/view.rs"));
        // A path with a slash starts at the top of the folder.
        assert!(allows("src/**/*.rs", "", "src/a/b.rs"));
        assert!(!allows("src/*.rs", "", "src/a/b.rs"));
        // Several, split by commas, but not inside braces.
        assert!(allows("*.md, *.toml", "", "Cargo.toml"));
        assert!(allows("*.{md,toml}", "", "docs/a.md"));
        // Excluded wins over included.
        assert!(!allows("src", "*.rs", "src/main.rs"));
        assert!(!allows("", "node_modules, target", "web/node_modules/x/index.js"));
        assert!(allows("", "node_modules", "src/node_modules_helper.rs"));
        // A broken pattern says so.
        assert!(PathFilter::new("src/[", "").is_err());
        assert_eq!(split_globs("a,{b,c}, d"), vec!["a", "{b,c}", "d"]);
    }

    #[test]
    fn replacing_keeps_line_breaks_and_only_the_lines_asked_for() {
        let text = "let a = 1;\r\nlet b = a;\r\nprint(a)";
        let (out, count) = replaced_text(text, &matcher("a", FindOptions {
            whole_word: true,
            ..FindOptions::default()
        }), "alpha", None);
        assert_eq!(out, "let alpha = 1;\r\nlet b = alpha;\r\nprint(alpha)");
        assert_eq!(count, 3);

        let (out, count) = replaced_text("x1\nx2\nx3\n", &plain("x"), "y", Some(&[2, 3]));
        assert_eq!((out.as_str(), count), ("x1\ny2\ny3\n", 2));

        // Groups fill in for a regular expression.
        let regex = FindOptions {
            regex: true,
            ..FindOptions::default()
        };
        let (out, _) = replaced_text("width=40\n", &matcher(r"(\w+)=(\d+)", regex), "$2:$1", None);
        assert_eq!(out, "40:width\n");
        // A line break put in follows the file's own.
        let (out, _) = replaced_text("a;b\r\n", &matcher(";", regex), r"\n", None);
        assert_eq!(out, "a\r\nb\r\n");
    }

    #[test]
    fn files_that_changed_since_the_search_are_left_alone() {
        let dir = scratch("replace");
        let path = dir.join("a.txt");
        fs::write(&path, "old old\nkeep\n").unwrap();
        let stamp = stamp_of(&fs::metadata(&path).unwrap());
        assert_eq!(
            replace_in_file(&path, &plain("old"), "new", None, stamp),
            Ok(2)
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "new new\nkeep\n");
        // The file is not as it was searched any more.
        fs::write(&path, "old and longer\n").unwrap();
        assert_eq!(
            replace_in_file(&path, &plain("old"), "new", None, stamp),
            Err(Unreplaced::Changed)
        );
        // Nothing left to replace is not an error.
        assert_eq!(replace_in_file(&path, &plain("zzz"), "new", None, None), Ok(0));
        fs::write(dir.join("b.bin"), b"old\0").unwrap();
        assert_eq!(
            replace_in_file(&dir.join("b.bin"), &plain("old"), "new", None, None),
            Err(Unreplaced::Unreadable)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn folders_are_walked_past_what_is_generated() {
        let dir = scratch("walk");
        for path in ["src/main.rs", "node_modules/pkg/index.js", ".git/config", "docs/a.md", ".env.example"] {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        }
        let mut found = walked_files(&dir);
        found.sort();
        assert_eq!(found, vec![".env.example", "docs/a.md", "src/main.rs"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
