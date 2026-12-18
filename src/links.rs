//! Detects file paths and URLs in a line of terminal text.
//!
//! Agents print paths in many shapes (`src/main.rs:42`, `Read(app/page.tsx)`,
//! `"a file.txt"`, `b/src/lib.rs`), so instead of guessing with a grammar we
//! enumerate candidate substrings around the pointer and keep the longest one
//! that actually exists on disk.

use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use url::Url;

/// Snapshot the destination when the menu opens. A file has both a path
/// for Finder and a URL for Chrome, which may include a query and fragment.
#[derive(Clone, Debug)]
pub struct MenuLink {
    pub path: Option<PathBuf>,
    pub url: Option<Url>,
}

impl MenuLink {
    pub fn file(path: PathBuf) -> Self {
        Self {
            url: Url::from_file_path(&path).ok(),
            path: Some(path),
        }
    }

    pub fn web(address: &str) -> Option<Self> {
        let url = Url::parse(address).ok()?;
        matches!(url.scheme(), "http" | "https").then_some(Self {
            path: None,
            url: Some(url),
        })
    }

    pub fn markdown(address: &str, folder: &Path, remote: bool) -> Option<Self> {
        use crate::markdown::{target, Target};
        let address = address.trim();
        match target(address, folder) {
            Target::Url(url) => Self::web(&url),
            Target::File(path) if !remote => {
                let mut link = Self::file(path);
                if let Some(url) = &mut link.url {
                    let (before, fragment) = address.split_once('#').map_or(
                        (address, None), |(before, fragment)| (before, Some(fragment)),
                    );
                    url.set_query(before.split_once('?').map(|(_, query)| query));
                    url.set_fragment(fragment);
                }
                Some(link)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    File {
        /// A file URL may also say which part of a page to display.
        file_url: Option<String>,
        path: PathBuf,
        is_dir: bool,
        line: Option<u32>,
        column: Option<u32>,
    },
    Url(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// Char range of the link within the line.
    pub range: Range<usize>,
    pub target: LinkTarget,
}

/// Answers whether a path exists: `Some(true)` for directories,
/// `Some(false)` for files, `None` when missing.
pub type Probe<'a> = &'a dyn Fn(&Path) -> Option<bool>;

pub fn fs_probe(path: &Path) -> Option<bool> {
    std::fs::metadata(path).ok().map(|m| m.is_dir())
}

/// Finds the file a relative path names when no base has it, as a bare
/// `main.rs` or a path that starts below the base, from how its path ends.
pub type Elsewhere<'a> = &'a dyn Fn(&str) -> Option<PathBuf>;

const MAX_CANDIDATES: usize = 96;

fn is_hard_delimiter(c: char) -> bool {
    c.is_whitespace() || matches!(c, '│' | '┃' | '║' | '|' | '<' | '>' | '⏺' | '⎿' | '•')
}

fn is_soft_delimiter(c: char) -> bool {
    matches!(
        c,
        '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '`' | ',' | ';' | ':' | '=' | '*' | '#'
    )
}

/// Finds the link under `index` (a char offset into `line`).
pub fn find_link_at(line: &[char], index: usize, bases: &[PathBuf], probe: Probe) -> Option<Link> {
    find_link(line, index, bases, probe, None)
}

fn find_link(
    line: &[char],
    index: usize,
    bases: &[PathBuf],
    probe: Probe,
    elsewhere: Option<Elsewhere>,
) -> Option<Link> {
    if index >= line.len() || is_hard_delimiter(line[index]) {
        return None;
    }
    let mut start = index;
    while start > 0 && !is_hard_delimiter(line[start - 1]) {
        start -= 1;
    }
    let mut end = index + 1;
    while end < line.len() && !is_hard_delimiter(line[end]) {
        end += 1;
    }

    if let Some(link) = find_url(line, start, end, index) {
        return Some(link);
    }
    if let Some(link) = find_path_in_token(line, start, end, index, bases, probe, elsewhere) {
        return Some(link);
    }
    find_quoted_path(line, index, bases, probe, elsewhere)
}

/// Finds every file path and URL in `text`, as byte ranges, for text that is
/// read rather than pointed at, such as a chat reply. `code` says the text
/// was written as code, so it may be one path with spaces in it. A relative
/// path no base has is looked for `elsewhere`.
pub fn find_links(
    text: &str,
    code: bool,
    bases: &[PathBuf],
    probe: Probe,
    elsewhere: Elsewhere,
) -> Vec<(Range<usize>, LinkTarget)> {
    let trimmed = text.trim();
    if code && trimmed.contains(char::is_whitespace) {
        if let Some((path, is_dir)) = resolve(trimmed, bases, probe, Some(elsewhere)) {
            let start = text.len() - text.trim_start().len();
            let target = LinkTarget::File {
                file_url: None,
                path,
                is_dir,
                line: None,
                column: None,
            };
            return vec![(start..start + trimmed.len(), target)];
        }
    }

    let chars: Vec<char> = text.chars().collect();
    let mut bytes: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
    bytes.push(text.len());
    let mut found = Vec::new();
    // Where the last link ended; the next may not begin before it.
    let mut floor = 0;
    let mut at = 0;
    while at < chars.len() {
        if is_hard_delimiter(chars[at]) {
            at += 1;
            continue;
        }
        let mut end = at;
        while end < chars.len() && !is_hard_delimiter(chars[end]) {
            end += 1;
        }
        let link = aim(&chars[at..end])
            .and_then(|offset| find_link(&chars, at + offset, bases, probe, Some(elsewhere)))
            .filter(|link| link.range.start >= floor && link.range.end > at);
        match link {
            Some(link) => {
                at = link.range.end;
                floor = link.range.end;
                found.push((bytes[link.range.start]..bytes[link.range.end], link.target));
            }
            None => at = end,
        }
    }
    found
}

/// Where in `token` to look for a link, if it may hold one. Words with no
/// slash and no `name.ext` in them are passed over unread, so the disk is
/// asked about few of them.
fn aim(token: &[char]) -> Option<usize> {
    let is_separator = |c: char| c == '/' || (cfg!(windows) && c == '\\');
    let named = token.windows(3).any(|w| {
        w[0].is_alphanumeric() && w[1] == '.' && w[2].is_alphanumeric()
    });
    let Some(last) = token.iter().rposition(|&c| is_separator(c)) else {
        return named.then(|| token.iter().position(|c| c.is_alphanumeric())).flatten();
    };
    // Just past the last slash is inside the path however it is wrapped,
    // as in `Read(app/page.tsx)` or `/etc/hosts.`.
    match token.get(last + 1) {
        Some(&c) if !is_soft_delimiter(c) && c != '.' => Some(last + 1),
        _ => token.iter().position(|c| c.is_alphanumeric()),
    }
}

fn find_url(line: &[char], start: usize, end: usize, index: usize) -> Option<Link> {
    let token: String = line[start..end].iter().collect();
    let scheme_at = ["https://", "http://", "file://"]
        .iter()
        .filter_map(|scheme| token.find(scheme))
        .min()?;
    let url_start = start + token[..scheme_at].chars().count();
    let mut url_end = end;
    while url_end > url_start {
        let c = line[url_end - 1];
        let unbalanced_paren = c == ')' && !line[url_start..url_end - 1].contains(&'(');
        if matches!(
            c,
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '`' | ']' | '}' | '*'
        ) || unbalanced_paren
        {
            url_end -= 1;
        } else {
            break;
        }
    }
    if index < url_start || index >= url_end {
        return None;
    }
    let url: String = line[url_start..url_end].iter().collect();
    let target = LinkTarget::from_uri(url)?;
    Some(Link {
        range: url_start..url_end,
        target,
    })
}

fn find_path_in_token(
    line: &[char],
    start: usize,
    end: usize,
    index: usize,
    bases: &[PathBuf],
    probe: Probe,
    elsewhere: Option<Elsewhere>,
) -> Option<Link> {
    let mut starts = vec![start];
    for i in start..=index {
        if is_soft_delimiter(line[i]) && i + 1 <= index {
            starts.push(i + 1);
        }
    }
    let mut ends = vec![end];
    for j in (index + 1..end).rev() {
        if is_soft_delimiter(line[j]) {
            ends.push(j);
        }
    }

    let mut tried = 0;
    for &s in &starts {
        for &e in &ends {
            // Sentences end in dots; paths rarely do.
            let mut e = e;
            while e > index + 1 && line[e - 1] == '.' {
                e -= 1;
            }
            if e <= s {
                continue;
            }
            tried += 1;
            if tried > MAX_CANDIDATES {
                return None;
            }
            let candidate: String = line[s..e].iter().collect();
            if let Some((path, is_dir)) = resolve(&candidate, bases, probe, elsewhere) {
                let (line_no, column, suffix_len) = parse_position(&line[e..]);
                return Some(Link {
                    range: s..e + suffix_len,
                    target: LinkTarget::File {
                        file_url: None,
                        path,
                        is_dir,
                        line: line_no,
                        column,
                    },
                });
            }
        }
    }
    None
}

/// Handles paths containing spaces when they are wrapped in quotes or backticks.
fn find_quoted_path(
    line: &[char],
    index: usize,
    bases: &[PathBuf],
    probe: Probe,
    elsewhere: Option<Elsewhere>,
) -> Option<Link> {
    for quote in ['`', '"', '\''] {
        let Some(open) = line[..index].iter().rposition(|&c| c == quote) else {
            continue;
        };
        let Some(close) = line[index..].iter().position(|&c| c == quote) else {
            continue;
        };
        let close = index + close;
        if close <= open + 1 || close - open > 400 {
            continue;
        }
        let candidate: String = line[open + 1..close].iter().collect();
        if let Some((path, is_dir)) = resolve(&candidate, bases, probe, elsewhere) {
            return Some(Link {
                range: open + 1..close,
                target: LinkTarget::File {
                    file_url: None,
                    path,
                    is_dir,
                    line: None,
                    column: None,
                },
            });
        }
    }
    None
}

fn resolve(
    candidate: &str,
    bases: &[PathBuf],
    probe: Probe,
    elsewhere: Option<Elsewhere>,
) -> Option<(PathBuf, bool)> {
    let trimmed = candidate.trim();
    if trimmed.is_empty()
        || trimmed.len() > 1024
        || trimmed
            .chars()
            .all(|c| matches!(c, '.' | '/' | '-' | '~' | '\\'))
        || !trimmed.chars().any(|c| c.is_alphanumeric())
    {
        return None;
    }

    let mut variants: Vec<&str> = vec![trimmed];
    // Git diff headers prefix paths with `a/` and `b/`.
    if let Some(rest) = trimmed
        .strip_prefix("a/")
        .or_else(|| trimmed.strip_prefix("b/"))
    {
        variants.push(rest);
    }
    if let Some(rest) = trimmed.strip_prefix("./") {
        variants.push(rest);
    }
    if cfg!(windows) {
        if let Some(rest) = trimmed.strip_prefix(".\\") {
            variants.push(rest);
        }
    }

    // The relative ones no base has.
    let mut unplaced = Vec::new();
    for variant in variants {
        let in_home = variant
            .strip_prefix("~/")
            .or_else(|| cfg!(windows).then(|| variant.strip_prefix("~\\")).flatten());
        if let Some(rest) = in_home {
            if let Some(home) = home_dir() {
                let path = home.join(rest);
                if let Some(is_dir) = probe(&path) {
                    return Some((normalize(&path), is_dir));
                }
            }
            continue;
        }
        let relative = Path::new(variant);
        if relative.is_absolute() {
            if let Some(is_dir) = probe(relative) {
                return Some((normalize(relative), is_dir));
            }
            continue;
        }
        for base in bases {
            let path = base.join(relative);
            if let Some(is_dir) = probe(&path) {
                return Some((normalize(&path), is_dir));
            }
        }
        // A Windows path like /src/a.rs is rooted on the base's drive.
        // After trying those drives, don't match a different file by suffix.
        if !relative.has_root() {
            unplaced.push(variant);
        }
    }
    let elsewhere = elsewhere?;
    let path = unplaced.into_iter().find_map(elsewhere)?;
    Some((normalize(&path), false))
}

/// Parses `:12`, `:12:5`, `:12-20`, `#L12` and `(12, 5)` suffixes.
/// Returns `(line, column, chars consumed)`.
fn parse_position(rest: &[char]) -> (Option<u32>, Option<u32>, usize) {
    fn number(chars: &[char], at: usize) -> Option<(u32, usize)> {
        let mut end = at;
        while end < chars.len() && chars[end].is_ascii_digit() && end - at < 9 {
            end += 1;
        }
        if end == at {
            return None;
        }
        let text: String = chars[at..end].iter().collect();
        text.parse().ok().map(|n| (n, end))
    }

    match rest.first() {
        Some(':') => {
            let Some((line, mut end)) = number(rest, 1) else {
                return (None, None, 0);
            };
            let mut column = None;
            if rest.get(end) == Some(&':') {
                if let Some((col, col_end)) = number(rest, end + 1) {
                    column = Some(col);
                    end = col_end;
                }
            } else if rest.get(end) == Some(&'-') {
                if let Some((_, range_end)) = number(rest, end + 1) {
                    end = range_end;
                }
            }
            (Some(line), column, end)
        }
        Some('#') if rest.get(1) == Some(&'L') => match number(rest, 2) {
            Some((line, end)) => (Some(line), None, end),
            None => (None, None, 0),
        },
        Some('(') => {
            let Some((line, mut end)) = number(rest, 1) else {
                return (None, None, 0);
            };
            let mut column = None;
            if rest.get(end) == Some(&',') {
                let mut at = end + 1;
                while rest.get(at) == Some(&' ') {
                    at += 1;
                }
                if let Some((col, col_end)) = number(rest, at) {
                    column = Some(col);
                    end = col_end;
                }
            }
            if rest.get(end) == Some(&')') {
                (Some(line), column, end + 1)
            } else {
                (None, None, 0)
            }
        }
        _ => (None, None, 0),
    }
}

pub use crate::platform::home_dir;

/// Lexically removes `.` and `..` so the same file always maps to one tab.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

impl LinkTarget {
    /// Both printed URLs and explicit terminal hyperlinks can point at files.
    pub fn from_uri(uri: String) -> Option<Self> {
        if !uri.starts_with("file://") {
            return Some(Self::Url(uri));
        }
        let mut url = Url::parse(&uri).ok()?;
        // Shells often include the local hostname in a terminal hyperlink.
        url.set_host(None).ok()?;
        let path = crate::platform::local_path(&crate::markdown::percent_decoded(url.path()), cfg!(windows));
        Some(Self::File {
            file_url: Some(url.into()),
            path,
            is_dir: false,
            line: None,
            column: None,
        })
    }

    pub fn into_menu(self) -> Option<MenuLink> {
        match self {
            Self::File { file_url: Some(address), path, .. } => Some(MenuLink {
                path: Some(path),
                url: Url::parse(&address).ok(),
            }),
            Self::File { path, .. } => Some(MenuLink::file(path)),
            Self::Url(address) => MenuLink::web(&address),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewer_link_uses_the_destination_and_keeps_the_case() {
        use crate::markdown::{parse, Block};
        let doc = parse(
            "[Open the updated viewer](reports/My%20Replay%20%231.html?model=low%20sol#case-90)",
            &|_, _| Vec::new(),
        );
        let Block::Paragraph(text) = &doc.blocks[0] else { panic!("expected a reply") };
        let address = text.spans[0].style.link.as_deref().unwrap();
        let folder = std::env::temp_dir();
        let link = MenuLink::markdown(address, &folder, false).unwrap();
        let url = link.url.unwrap();
        assert_eq!(link.path.unwrap(), folder.join("reports/My Replay #1.html"));
        assert!(url.as_str().ends_with("/reports/My%20Replay%20%231.html?model=low%20sol#case-90"));
        let explicit = MenuLink::markdown(url.as_str(), &folder, false).unwrap();
        assert_eq!(explicit.url.unwrap(), url);
        assert_eq!(explicit.path.unwrap(), url.to_file_path().unwrap());
    }

    #[test]
    fn file_menu_escapes_literal_percent_and_hash_once() {
        let path = std::env::temp_dir().join("100% #90.html");
        let address = crate::markdown::address(&path, None);
        let link = MenuLink::markdown(&address, Path::new(""), false).unwrap();
        assert_eq!(link.path.unwrap(), path);
        assert!(link.url.unwrap().as_str().ends_with("/100%25%20%2390.html"));
    }

    #[test]
    fn terminal_file_links_keep_viewer_state_out_of_the_path() {
        let file = std::env::temp_dir().join("review #1.html");
        let uri = format!("{}?model=medium#case-90", Url::from_file_path(&file).unwrap());
        let printed = link_at(&uri, "review", &|_| None).unwrap().target;
        let explicit = LinkTarget::from_uri(uri.clone()).unwrap();
        assert_eq!(printed, explicit);
        let menu = printed.into_menu().unwrap();
        assert_eq!(menu.path.unwrap(), file);
        assert_eq!(menu.url.unwrap().as_str(), uri);
    }

    #[test]
    fn chrome_only_receives_local_files_and_web_links() {
        let folder = std::env::temp_dir();
        for remote in [false, true] {
            for address in ["https://example.com/view?a=1&b=2#90", "http://localhost:8080/report"] {
                let link = MenuLink::markdown(address, &folder, remote).unwrap();
                assert_eq!(link.url.unwrap().as_str(), address);
                assert!(link.path.is_none());
            }
            for address in ["", "#here", "mailto:me@example.com", "javascript:alert(1)", "ssh://host"] {
                assert!(MenuLink::markdown(address, &folder, remote).is_none());
            }
        }
        for address in ["report.html", "/tmp/report.html", "file:///tmp/report.html"] {
            assert!(MenuLink::markdown(address, &folder, true).is_none());
        }
    }

    fn probe_for(
        files: &'static [&'static str],
        dirs: &'static [&'static str],
    ) -> impl Fn(&Path) -> Option<bool> {
        move |path: &Path| {
            if dirs.iter().any(|d| Path::new(d) == path) {
                Some(true)
            } else if files.iter().any(|f| Path::new(f) == path) {
                Some(false)
            } else {
                None
            }
        }
    }

    fn link_at(text: &str, needle: &str, probe: Probe) -> Option<Link> {
        let chars: Vec<char> = text.chars().collect();
        let byte = text.find(needle).expect("needle in text");
        let index = text[..byte].chars().count() + needle.chars().count() / 2;
        find_link_at(&chars, index, &[PathBuf::from("/repo")], probe)
    }

    fn file(path: &str, line: Option<u32>, column: Option<u32>) -> LinkTarget {
        LinkTarget::File {
            file_url: None,
            path: PathBuf::from(path),
            is_dir: false,
            line,
            column,
        }
    }

    #[test]
    fn relative_path_with_line_and_column() {
        let probe = probe_for(&["/repo/src/main.rs"], &[]);
        let link = link_at("error at src/main.rs:42:7 here", "main", &probe).unwrap();
        assert_eq!(link.target, file("/repo/src/main.rs", Some(42), Some(7)));
        let text: Vec<char> = "error at src/main.rs:42:7 here".chars().collect();
        let matched: String = text[link.range].iter().collect();
        assert_eq!(matched, "src/main.rs:42:7");
    }

    #[test]
    fn tool_call_wrapping() {
        let probe = probe_for(&["/repo/src/app.rs"], &[]);
        let link = link_at("⏺ Update(src/app.rs)", "app", &probe).unwrap();
        assert_eq!(link.target, file("/repo/src/app.rs", None, None));
    }

    #[test]
    fn path_with_brackets_and_parens() {
        let probe = probe_for(&["/repo/app/(site)/[id]/page.tsx"], &[]);
        let link = link_at("Read(app/(site)/[id]/page.tsx)", "page", &probe).unwrap();
        assert_eq!(
            link.target,
            file("/repo/app/(site)/[id]/page.tsx", None, None)
        );
    }

    #[test]
    fn absolute_path_and_trailing_period() {
        let probe = probe_for(&["/etc/hosts"], &[]);
        let link = link_at("See /etc/hosts.", "hosts", &probe).unwrap();
        assert_eq!(link.target, file("/etc/hosts", None, None));
    }

    #[test]
    fn git_diff_prefix() {
        let probe = probe_for(&["/repo/src/lib.rs"], &[]);
        let link = link_at("+++ b/src/lib.rs", "lib", &probe).unwrap();
        assert_eq!(link.target, file("/repo/src/lib.rs", None, None));
    }

    #[test]
    fn quoted_path_with_spaces() {
        let probe = probe_for(&["/repo/my notes/todo list.md"], &[]);
        let link = link_at("opened `my notes/todo list.md` ok", "todo", &probe).unwrap();
        assert_eq!(link.target, file("/repo/my notes/todo list.md", None, None));
    }

    #[test]
    fn hash_line_suffix_and_paren_position() {
        let probe = probe_for(&["/repo/a.ts"], &[]);
        assert_eq!(
            link_at("a.ts#L12", "a.ts", &probe).unwrap().target,
            file("/repo/a.ts", Some(12), None)
        );
        assert_eq!(
            link_at("a.ts(3, 9): error", "a.ts", &probe).unwrap().target,
            file("/repo/a.ts", Some(3), Some(9))
        );
    }

    #[test]
    fn directories_resolve() {
        let probe = probe_for(&[], &["/repo/src"]);
        let link = link_at("ls src/", "src", &probe).unwrap();
        assert_eq!(
            link.target,
            LinkTarget::File {
                file_url: None,
                path: PathBuf::from("/repo/src"),
                is_dir: true,
                line: None,
                column: None
            }
        );
    }

    #[test]
    fn urls() {
        let probe = probe_for(&[], &[]);
        let link = link_at("docs (https://example.com/a?b=1).", "example", &probe).unwrap();
        assert_eq!(
            link.target,
            LinkTarget::Url("https://example.com/a?b=1".into())
        );
    }

    fn links_in(text: &str, code: bool, probe: Probe) -> Vec<(String, LinkTarget)> {
        links_found_elsewhere(text, code, probe, &|_| None)
    }

    fn links_found_elsewhere(
        text: &str,
        code: bool,
        probe: Probe,
        elsewhere: Elsewhere,
    ) -> Vec<(String, LinkTarget)> {
        find_links(text, code, &[PathBuf::from("/repo")], probe, elsewhere)
            .into_iter()
            .map(|(range, target)| (text[range].to_string(), target))
            .collect()
    }

    #[test]
    fn a_reply_names_a_path_at_the_end_of_a_sentence() {
        let probe = probe_for(&["/w/ansa/src/tasks/broker-task-classification.ts"], &[]);
        let found = links_in(
            "The full path is /w/ansa/src/tasks/broker-task-classification.ts.",
            false,
            &probe,
        );
        assert_eq!(
            found,
            vec![(
                "/w/ansa/src/tasks/broker-task-classification.ts".to_string(),
                file("/w/ansa/src/tasks/broker-task-classification.ts", None, None)
            )]
        );
    }

    #[test]
    fn a_reply_names_several_things() {
        let probe = probe_for(&["/repo/src/main.rs", "/repo/README.md"], &[]);
        let found = links_in(
            "Changed src/main.rs:42 (and README.md), see https://example.com/a. Not src/nope.rs or e.g. this.",
            false,
            &probe,
        );
        assert_eq!(
            found,
            vec![
                ("src/main.rs:42".to_string(), file("/repo/src/main.rs", Some(42), None)),
                ("README.md".to_string(), file("/repo/README.md", None, None)),
                (
                    "https://example.com/a".to_string(),
                    LinkTarget::Url("https://example.com/a".into())
                ),
            ]
        );
    }

    #[test]
    fn two_paths_in_one_word() {
        let probe = probe_for(&["/repo/a.rs", "/repo/b.rs"], &[]);
        let found: Vec<String> = links_in("a.rs,b.rs", false, &probe)
            .into_iter()
            .map(|(text, _)| text)
            .collect();
        assert_eq!(found, ["a.rs", "b.rs"]);
    }

    #[test]
    fn code_may_be_one_path_with_spaces() {
        let probe = probe_for(&["/repo/my notes/todo list.md"], &[]);
        assert_eq!(
            links_in("my notes/todo list.md", true, &probe),
            vec![(
                "my notes/todo list.md".to_string(),
                file("/repo/my notes/todo list.md", None, None)
            )]
        );
        assert!(links_in("my notes/todo list.md", false, &probe).is_empty());
    }

    #[test]
    fn a_path_no_base_has_is_looked_for_elsewhere() {
        let probe = probe_for(&["/repo/README.md"], &[]);
        let asked = std::cell::RefCell::new(Vec::new());
        let elsewhere = |tail: &str| {
            asked.borrow_mut().push(tail.to_string());
            match tail {
                "source-processing.ts" => Some(PathBuf::from("/repo/svc/tasks/source-processing.ts")),
                "tasks/prompt.ts" => Some(PathBuf::from("/repo/svc/tasks/prompt.ts")),
                _ => None,
            }
        };
        let found = links_found_elsewhere(
            "Schema at source-processing.ts:57, then tasks/prompt.ts and README.md.",
            false,
            &probe,
            &elsewhere,
        );
        assert_eq!(
            found,
            vec![
                (
                    "source-processing.ts:57".to_string(),
                    file("/repo/svc/tasks/source-processing.ts", Some(57), None)
                ),
                ("tasks/prompt.ts".to_string(), file("/repo/svc/tasks/prompt.ts", None, None)),
                ("README.md".to_string(), file("/repo/README.md", None, None)),
            ]
        );
        // What a base has is not looked for elsewhere, nor are absolute
        // paths and paths in the home folder.
        asked.borrow_mut().clear();
        links_found_elsewhere("See /etc/nope.rs and ~/nope.rs", false, &probe, &elsewhere);
        assert!(asked.borrow().is_empty(), "{:?}", asked.borrow());
    }

    #[test]
    fn a_diff_prefix_finds_the_file_in_a_base_before_elsewhere() {
        let probe = probe_for(&["/repo/src/lib.rs"], &[]);
        let elsewhere = |_: &str| Some(PathBuf::from("/repo/vendor/b/src/lib.rs"));
        assert_eq!(
            links_found_elsewhere("+++ b/src/lib.rs", false, &probe, &elsewhere),
            vec![("b/src/lib.rs".to_string(), file("/repo/src/lib.rs", None, None))]
        );
    }

    #[test]
    fn missing_files_are_not_links() {
        let probe = probe_for(&[], &[]);
        assert!(link_at("nothing src/nope.rs here", "nope", &probe).is_none());
        assert!(link_at("plain words", "words", &probe).is_none());
    }
}
