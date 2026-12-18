//! Files mentioned in a chat's messages, as `@path`: what dropping a file
//! on the page or picking one after `@` puts in the message box where the
//! cursor is, where an `@` being typed is, and what ⌘L takes from a file or
//! a terminal. The mentions stay in the text, as the agent is sent them.

use std::ops::Range;
use std::path::{Path, PathBuf};

/// What the agent is sent for `path`: an `@` mention relative to the chat's
/// folder, quoted when it holds a space.
pub fn mention(path: &Path, cwd: &Path) -> String {
    let shown = path
        .strip_prefix(cwd)
        .ok()
        .filter(|relative| !relative.as_os_str().is_empty())
        .unwrap_or(path)
        .to_string_lossy();
    if shown.contains(char::is_whitespace) {
        format!("@\"{shown}\"")
    } else {
        format!("@{shown}")
    }
}

/// The `@` mention being typed just before `cursor` in `text`: the range
/// from the `@` to the cursor, while what follows the `@` is one word. An
/// `@` inside a word, as in an email address, starts none.
pub fn mention_at(text: &str, cursor: usize) -> Option<Range<usize>> {
    let before = text.get(..cursor)?;
    let at = before.rfind('@')?;
    let typed = &before[at + 1..];
    let starts_word = before[..at]
        .chars()
        .next_back()
        .is_none_or(|c| c.is_whitespace() || "([{\"'`".contains(c));
    let ends_word = text[cursor..]
        .chars()
        .next()
        .is_none_or(char::is_whitespace);
    let one_word = !typed.contains(|c: char| c.is_whitespace() || c == '"' || c == '@');
    (starts_word && ends_word && one_word).then_some(at..cursor)
}

/// Something put in a chat's message box from elsewhere in the window with
/// ⌘L, as an editor puts code in the chat beside it.
#[derive(Clone, Debug, PartialEq)]
pub struct Quote {
    /// The file it is from; none for a terminal's output.
    pub path: Option<PathBuf>,
    /// The lines of the file it holds, counting from 1.
    pub lines: Option<(u32, u32)>,
    /// What was selected; none for the whole file, which is mentioned.
    pub text: Option<String>,
}

impl Quote {
    /// How it is written in the message box of a chat in `cwd`: the file
    /// and lines, then what was selected as code; or a mention of the
    /// whole file.
    pub fn written(&self, cwd: &Path) -> String {
        let Some(text) = &self.text else {
            return self
                .path
                .as_ref()
                .map(|path| mention(path, cwd))
                .unwrap_or_default();
        };
        let text = text.trim_end_matches('\n');
        // The fence is longer than any run of backticks in the code.
        let mut longest = 0;
        let mut run = 0;
        for c in text.chars() {
            run = if c == '`' { run + 1 } else { 0 };
            longest = longest.max(run);
        }
        let fence = "`".repeat(longest.max(2) + 1);
        let language = self
            .path
            .as_ref()
            .and_then(|path| path.extension())
            .map(|extension| extension.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut out = String::new();
        if let Some(path) = &self.path {
            let shown = path
                .strip_prefix(cwd)
                .ok()
                .filter(|relative| !relative.as_os_str().is_empty())
                .unwrap_or(path)
                .to_string_lossy();
            out.push_str(&shown);
            match self.lines {
                Some((first, last)) if first == last => out.push_str(&format!(":{first}")),
                Some((first, last)) => out.push_str(&format!(":{first}-{last}")),
                None => {}
            }
            out.push('\n');
        }
        out.push_str(&format!("{fence}{language}\n{text}\n{fence}"));
        out
    }
}

/// Splits the mentions at the front of a message off from the rest: the
/// files they name, and the text after them. Only mentions of files that
/// exist count, so `@someone` stays part of the text.
pub fn split<'a>(message: &'a str, cwd: &Path) -> (Vec<PathBuf>, &'a str) {
    let mut attached = Vec::new();
    let mut rest = message;
    while let Some((shown, after)) = leading_mention(rest.trim_start()) {
        let path = Path::new(shown);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            cwd.join(path)
        };
        if !path.exists() {
            break;
        }
        attached.push(path);
        rest = after;
    }
    if attached.is_empty() {
        (attached, message)
    } else {
        (attached, rest.trim_start())
    }
}

/// The path named by a mention at the very start of `text`, and what
/// follows it.
fn leading_mention(text: &str) -> Option<(&str, &str)> {
    let body = text.strip_prefix('@')?;
    let (shown, after) = match body.strip_prefix('"') {
        Some(quoted) => {
            let end = quoted.find('"')?;
            (&quoted[..end], &quoted[end + 1..])
        }
        None => body.split_at(body.find(char::is_whitespace).unwrap_or(body.len())),
    };
    let ends_cleanly = after.is_empty() || after.starts_with(char::is_whitespace);
    (!shown.is_empty() && ends_cleanly).then_some((shown, after))
}

/// A message's text as a title: its first line, or failing that the names
/// of what it attached.
pub fn title_line(message: &str, cwd: &Path) -> Option<String> {
    let (attached, text) = split(message, cwd);
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
        .or_else(|| (!attached.is_empty()).then(|| names(&attached)))
}

fn names(paths: &[PathBuf]) -> String {
    paths.iter().map(|path| name(path)).collect::<Vec<_>>().join(", ")
}

fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mention_is_typed_after_a_space_or_at_the_start() {
        assert_eq!(mention_at("@", 1), Some(0..1));
        assert_eq!(mention_at("look at @src/ma", 15), Some(8..15));
        assert_eq!(mention_at("look at @src/ma and", 15), Some(8..15));
        assert_eq!(mention_at("(@main", 6), Some(1..6));
        // Not in an email address, nor once a space ends it.
        assert_eq!(mention_at("me@example", 10), None);
        assert_eq!(mention_at("@src/main.rs ", 13), None);
        // Nor with the cursor inside the word.
        assert_eq!(mention_at("@src/main.rs", 4), None);
        assert_eq!(mention_at("no at sign", 5), None);
    }

    #[test]
    fn a_quote_names_its_file_and_lines() {
        let cwd = Path::new("/work/app");
        let quote = Quote {
            path: Some(PathBuf::from("/work/app/src/main.rs")),
            lines: Some((10, 12)),
            text: Some("fn main() {\n}\n".into()),
        };
        assert_eq!(quote.written(cwd), "src/main.rs:10-12\n```rs\nfn main() {\n}\n```");
        let one_line = Quote {
            lines: Some((3, 3)),
            ..quote.clone()
        };
        assert!(one_line.written(cwd).starts_with("src/main.rs:3\n"));
        let whole = Quote {
            text: None,
            ..quote
        };
        assert_eq!(whole.written(cwd), "@src/main.rs");
    }

    #[test]
    fn terminal_output_is_quoted_with_a_longer_fence_round_backticks() {
        let quote = Quote {
            path: None,
            lines: None,
            text: Some("```\nok\n```".into()),
        };
        assert_eq!(quote.written(Path::new("/")), "````\n```\nok\n```\n````");
    }


    /// A scratch folder holding a few files, removed afterwards.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("nexus-attachments-{name}-{}", std::process::id()));
            std::fs::create_dir_all(path.join("src")).unwrap();
            for file in ["shot.png", "src/main.rs", "my notes.md"] {
                std::fs::write(path.join(file), "").unwrap();
            }
            Scratch(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn mentions_are_relative_and_quoted_when_spaced() {
        let cwd = Path::new("/work/app");
        assert_eq!(mention(Path::new("/work/app/src/main.rs"), cwd), "@src/main.rs");
        assert_eq!(mention(Path::new("/etc/hosts"), cwd), "@/etc/hosts");
        assert_eq!(mention(Path::new("/work/app/my notes.md"), cwd), "@\"my notes.md\"");
        assert_eq!(mention(Path::new("/work/app"), cwd), "@/work/app");
    }

    #[test]
    fn mentions_at_the_start_are_told_from_the_text() {
        let dir = Scratch::new("sent");
        let cwd = dir.0.as_path();
        let attached = vec![
            cwd.join("shot.png"),
            cwd.join("my notes.md"),
            cwd.join("src"),
            cwd.join("src/main.rs"),
        ];
        let message = "@shot.png @\"my notes.md\" @src @src/main.rs what's wrong here?\nsecond line";
        let (read, text) = split(message, cwd);
        assert_eq!(read, attached);
        assert_eq!(text, "what's wrong here?\nsecond line");
    }

    #[test]
    fn a_message_of_only_mentions_is_titled_by_their_names() {
        let dir = Scratch::new("only");
        let cwd = dir.0.as_path();
        let message = "@shot.png";
        assert_eq!(split(message, cwd), (vec![cwd.join("shot.png")], ""));
        assert_eq!(title_line(message, cwd).as_deref(), Some("shot.png"));
    }

    #[test]
    fn mentions_of_nothing_stay_text() {
        let dir = Scratch::new("nothing");
        let cwd = dir.0.as_path();
        for message in [
            "@someone please look",
            "plain text @shot.png",
            "@shot.pngx trailing",
            "@\"my notes.md\"x",
            "@",
            "",
        ] {
            assert_eq!(split(message, cwd), (Vec::new(), message), "{message:?}");
        }
        // Mentions stop at the first that names nothing.
        let (read, text) = split("@shot.png @someone hi", cwd);
        assert_eq!(read, vec![cwd.join("shot.png")]);
        assert_eq!(text, "@someone hi");
    }

    #[test]
    fn titles_skip_the_mentions() {
        let dir = Scratch::new("titles");
        let cwd = dir.0.as_path();
        assert_eq!(
            title_line("@src/main.rs \n\n fix the bug ", cwd).as_deref(),
            Some("fix the bug")
        );
        assert_eq!(title_line("hello", cwd).as_deref(), Some("hello"));
        assert_eq!(title_line("  ", cwd), None);
    }
}
