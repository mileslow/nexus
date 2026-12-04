//! What a file looked like before a chat changed it, so the file can be
//! shown with the chat's changes marked in it, as Cursor shows an agent's.
//!
//! Claude Code says what each file held before it changed it. Codex only
//! says what it changed, so its changes are taken back out of the file as
//! it is now, newest first, by finding the lines each one left.

use std::sync::Arc;

use super::transcript::{DiffLine, FileDiff, LineKind};

/// What a chat did to one file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileEdits {
    /// The file's text before the chat first changed it, when the agent
    /// said: empty when the chat created it.
    pub original: Option<Arc<str>>,
    /// Each change the chat made to it, in the order they were made.
    pub diffs: Vec<FileDiff>,
}

/// The file's text before the chat changed it, given its text `now`.
/// `None` when the chat did not change it, or when that cannot be worked
/// out because the file has since changed where the chat changed it.
pub fn before(now: &str, edits: &FileEdits) -> Option<String> {
    if edits.diffs.is_empty() {
        return None;
    }
    if let Some(original) = &edits.original {
        return Some(original.to_string());
    }
    let mut lines: Vec<String> = lines_of(now).map(str::to_owned).collect();
    for diff in edits.diffs.iter().rev() {
        take_back(&mut lines, diff)?;
    }
    let mut text = lines.join("\n");
    if !lines.is_empty() && now.ends_with('\n') {
        text.push('\n');
    }
    Some(text)
}

/// The lines of `text`, without the line break each ends with.
fn lines_of(text: &str) -> impl Iterator<Item = &str> {
    let body = text.strip_suffix('\n').unwrap_or(text);
    body.split('\n')
        .filter(move |_| !text.is_empty())
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
}

/// Undoes one change in `lines`, its last part first so that the places
/// of the parts before it stay where they were.
fn take_back(lines: &mut Vec<String>, diff: &FileDiff) -> Option<()> {
    if diff.truncated {
        return None;
    }
    let parts: Vec<&[DiffLine]> = diff
        .lines
        .split(|line| line.kind == LineKind::Gap)
        .filter(|part| !part.is_empty())
        .collect();
    for part in parts.into_iter().rev() {
        let left: Vec<&str> = part
            .iter()
            .filter(|line| line.kind != LineKind::Removed)
            .map(|line| line.text.as_str())
            .collect();
        let was: Vec<&str> = part
            .iter()
            .filter(|line| line.kind != LineKind::Added)
            .map(|line| line.text.as_str())
            .collect();
        let at = if left.is_empty() {
            // Only lines taken away, with nothing beside them to find the
            // place by, unless they were all there was.
            lines.is_empty().then_some(0)?
        } else {
            // Where the part's first kept line is, to choose between two
            // places that read the same.
            let near = part
                .iter()
                .find(|line| line.kind != LineKind::Removed)
                .and_then(|line| line.number)
                .map(|number| number.saturating_sub(1) as usize);
            find(lines, &left, near)?
        };
        lines.splice(at..at + left.len(), was.iter().map(|line| line.to_string()));
    }
    Some(())
}

/// Where `run` appears in `lines`: the place nearest `near` when there is
/// more than one, or the first.
fn find(lines: &[String], run: &[&str], near: Option<usize>) -> Option<usize> {
    if run.len() > lines.len() {
        return None;
    }
    let mut places = (0..=lines.len() - run.len()).filter(|&at| {
        lines[at..at + run.len()]
            .iter()
            .zip(run)
            .all(|(line, wanted)| line == wanted)
    });
    match near {
        Some(near) => places.min_by_key(|at| at.abs_diff(near)),
        None => places.next(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edits(diffs: Vec<FileDiff>) -> FileEdits {
        FileEdits {
            original: None,
            diffs,
        }
    }

    #[test]
    fn what_claude_said_the_file_held_is_taken_as_it_is() {
        let edits = FileEdits {
            original: Some("old\n".into()),
            diffs: vec![FileDiff::between("old\n", "new\n")],
        };
        assert_eq!(before("new\nand more\n", &edits).as_deref(), Some("old\n"));
        // A file the chat never changed has nothing to compare against.
        assert_eq!(before("x\n", &FileEdits::default()), None);
    }

    #[test]
    fn codex_changes_are_taken_back_newest_first() {
        let original = "fn main() {\n    let a = 1;\n    let b = 2;\n    print(a);\n}\n";
        let first = "fn main() {\n    let a = 10;\n    let b = 2;\n    print(a);\n}\n";
        let now = "fn main() {\n    let a = 10;\n    let b = 2;\n    print(a, b);\n}\n";
        let diffs = vec![
            FileDiff::unified("@@ -1,3 +1,3 @@\n fn main() {\n-    let a = 1;\n+    let a = 10;\n     let b = 2;\n"),
            FileDiff::unified("@@ -3,3 +3,3 @@\n     let b = 2;\n-    print(a);\n+    print(a, b);\n }\n"),
        ];
        assert_eq!(before(first, &edits(diffs[..1].to_vec())).as_deref(), Some(original));
        assert_eq!(before(now, &edits(diffs)).as_deref(), Some(original));
    }

    #[test]
    fn a_change_in_two_places_is_taken_back_in_both() {
        let original = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n";
        let now = "a\nB\nc\nd\ne\nf\ng\nh\nI\nj\n";
        let diff = FileDiff::unified(
            "@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n@@ -8,3 +8,3 @@\n h\n-i\n+I\n j\n",
        );
        assert_eq!(before(now, &edits(vec![diff])).as_deref(), Some(original));
    }

    #[test]
    fn lines_that_read_the_same_are_told_apart_by_where_they_were() {
        let original = "x\nend\nx\nend\n";
        let now = "x\nend\ny\nend\n";
        let diff = FileDiff::unified("@@ -3,2 +3,2 @@\n-x\n+y\n end\n");
        assert_eq!(before(now, &edits(vec![diff])).as_deref(), Some(original));
        // Lines only added, found by what they say.
        let diff = FileDiff::unified("@@ -1,1 +1,2 @@\n keep\n+new\n");
        assert_eq!(before("keep\nnew\n", &edits(vec![diff])).as_deref(), Some("keep\n"));
    }

    #[test]
    fn a_file_changed_since_where_the_chat_changed_it_is_not_guessed_at() {
        let diff = FileDiff::unified("@@ -1,2 +1,2 @@\n a\n-b\n+c\n");
        assert_eq!(before("a\nsomething else\n", &edits(vec![diff])), None);
        let mut long = FileDiff::unified("@@ -1 +1 @@\n-a\n+b\n");
        long.truncated = true;
        assert_eq!(before("b\n", &edits(vec![long])), None);
    }

    #[test]
    fn line_endings_and_a_missing_last_break_are_kept_apart_from_the_text() {
        let diff = FileDiff::unified("@@ -1,2 +1,2 @@\n one\n-two\n+three\n");
        assert_eq!(before("one\r\nthree\r\n", &edits(vec![diff.clone()])).as_deref(), Some("one\ntwo\n"));
        assert_eq!(before("one\nthree", &edits(vec![diff])).as_deref(), Some("one\ntwo"));
    }
}
