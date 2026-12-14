//! Files and pictures dropped on a chat page. They show as tiles, the way
//! chat apps show attachments: a thumbnail for a picture and a card with its
//! name for anything else, in the message box and in the message once sent.
//! What the agent is sent is still the plain `@path` mention of each, ahead
//! of the text, which is also what a chat log holds; a message read back
//! from one is shown with its tiles again.

use std::ops::Range;
use std::path::{Path, PathBuf};

use gpui::{
    div, img, prelude::*, AnyElement, App, ClickEvent, ElementId, MouseButton, ObjectFit,
    SharedString, Window,
};

use super::style;
use crate::assets::icon;
use crate::scale::px;
use crate::theme;

const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg"];

/// Where tiles are drawn, which sets how big a picture is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// The box a message is typed in: small squares.
    Composer,
    /// A message in the conversation: pictures large enough to make out.
    Message,
}

/// Height of a card for a file, and of a picture in the message box.
const TILE: f32 = 48.;
/// Height of a picture in a sent message.
const PICTURE: f32 = 112.;

/// What a click on a tile, or on its ×, does.
pub type Handler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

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

/// The message the agent is sent: a mention of each attachment, then the
/// text.
pub fn compose(attached: &[PathBuf], text: &str, cwd: &Path) -> String {
    attached
        .iter()
        .map(|path| mention(path, cwd))
        .chain(Some(text.to_string()).filter(|text| !text.is_empty()))
        .collect::<Vec<_>>()
        .join(" ")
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

pub fn is_image(path: &Path) -> bool {
    path.extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
        .is_some_and(|extension| IMAGE_EXTENSIONS.contains(&extension.as_str()))
}

/// What sort of file a card says it is: its extension, or "Folder".
fn kind(path: &Path) -> String {
    if path.is_dir() {
        return "Folder".to_string();
    }
    path.extension()
        .map(|extension| extension.to_string_lossy().to_uppercase())
        .filter(|extension| !extension.is_empty())
        .unwrap_or_else(|| "File".to_string())
}

/// A row of tiles, one per path. `open(index)` makes what clicking a tile
/// does; `remove(index)`, when given, what its × does.
pub fn tiles(
    id: impl Into<ElementId>,
    paths: &[PathBuf],
    place: Place,
    open: impl Fn(usize) -> Handler,
    remove: Option<&dyn Fn(usize) -> Handler>,
) -> AnyElement {
    div()
        .id(id)
        .flex()
        .flex_wrap()
        .gap(px(8.))
        .children(paths.iter().enumerate().map(|(index, path)| {
            tile(path, place, index, open(index), remove.map(|remove| remove(index)))
        }))
        .into_any_element()
}

fn tile(
    path: &Path,
    place: Place,
    index: usize,
    open: Handler,
    remove: Option<Handler>,
) -> AnyElement {
    let picture = is_image(path);
    let removable = remove.is_some();
    let body = if picture {
        let height = match place {
            Place::Composer => TILE,
            Place::Message => PICTURE,
        };
        // The picture keeps its shape: as tall as the frame and as wide as
        // that makes it, or, if that is too wide, as wide as allowed and
        // shorter. It is not cropped to fill the frame, as GPUI draws a
        // cropped picture past its box.
        let picture = img(path.to_path_buf())
            .h(px(height))
            .max_w(px(height * 2.4))
            .object_fit(ObjectFit::Contain)
            .rounded(px(style::RADIUS))
            .with_fallback(|| {
                div()
                    .w(px(TILE))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("image", px(18.), theme::text_faint()))
                    .into_any_element()
            });
        // The frame stays the same height whatever the picture's shape, and
        // while it loads.
        div()
            .p(px(1.))
            .rounded(px(style::RADIUS + 1.))
            .border_1()
            .border_color(style::edge())
            .bg(style::inset())
            .child(
                div()
                    .h(px(height))
                    .min_w(px(TILE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(picture),
            )
    } else {
        let folder = path.is_dir();
        div()
            .h(px(TILE))
            .max_w(px(240.))
            .pl(px(6.))
            .pr(px(if removable { 26. } else { 12. }))
            .flex()
            .items_center()
            .gap(px(9.))
            .rounded(px(style::RADIUS + 1.))
            .border_1()
            .border_color(style::edge())
            .bg(style::inset())
            .child(
                div()
                    .size(px(TILE - 14.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(style::RADIUS))
                    .bg(style::alpha(theme::accent(), 0.16))
                    .child(icon(
                        if folder { "folder" } else { "file" },
                        px(16.),
                        theme::accent(),
                    )),
            )
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    // Two short lines sit close together.
                    .line_height(gpui::relative(1.3))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(style::SMALL_TEXT + 0.5))
                            .text_color(theme::text())
                            .child(SharedString::from(name(path))),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(style::SMALL_TEXT - 1.))
                            .text_color(theme::text_faint())
                            .child(SharedString::from(kind(path))),
                    ),
            )
    };
    div()
        .id(ElementId::from(("attachment", index)))
        .group("attachment")
        .relative()
        .flex_none()
        .cursor_pointer()
        .hover(|style| style.opacity(0.88))
        .child(body)
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            open(event, window, cx);
        })
        .when_some(remove, |tile, remove| {
            tile.child(
                div()
                    .id(("attachment-remove", index))
                    .absolute()
                    .top(px(4.))
                    .right(px(4.))
                    .size(px(18.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(style::surface())
                    .border_1()
                    .border_color(style::edge())
                    .invisible()
                    .group_hover("attachment", |style| style.visible())
                    .hover(|style| style.border_color(theme::border_strong()))
                    .child(icon("close", px(10.), theme::text_muted()))
                    // Not a click on the tile, which would open it.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |event, window, cx| {
                        cx.stop_propagation();
                        remove(event, window, cx);
                    }),
            )
        })
        .into_any_element()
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
    fn what_is_sent_reads_back_as_the_same_attachments() {
        let dir = Scratch::new("sent");
        let cwd = dir.0.as_path();
        let attached = vec![
            cwd.join("shot.png"),
            cwd.join("my notes.md"),
            cwd.join("src"),
            cwd.join("src/main.rs"),
        ];
        let message = compose(&attached, "what's wrong here?\nsecond line", cwd);
        assert_eq!(
            message,
            "@shot.png @\"my notes.md\" @src @src/main.rs what's wrong here?\nsecond line"
        );
        let (read, text) = split(&message, cwd);
        assert_eq!(read, attached);
        assert_eq!(text, "what's wrong here?\nsecond line");
    }

    #[test]
    fn a_message_of_only_attachments_has_no_text() {
        let dir = Scratch::new("only");
        let cwd = dir.0.as_path();
        let attached = vec![cwd.join("shot.png")];
        let message = compose(&attached, "", cwd);
        assert_eq!(message, "@shot.png");
        assert_eq!(split(&message, cwd), (attached, ""));
        assert_eq!(title_line(&message, cwd).as_deref(), Some("shot.png"));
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

    #[test]
    fn pictures_are_told_apart_by_extension() {
        assert!(is_image(Path::new("a/Shot.PNG")));
        assert!(is_image(Path::new("b.jpeg")));
        assert!(!is_image(Path::new("main.rs")));
        assert!(!is_image(Path::new("png")));
    }
}
