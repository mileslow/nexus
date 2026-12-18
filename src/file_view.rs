//! A file viewer: virtualized lines, background syntax highlighting,
//! jump-to-line, automatic reload when the file changes, and an inline diff
//! of what changed since the last commit. A file an agent chat changed can
//! be looked over as Cursor shows an agent's work: compared with how it was
//! before the chat, with a bar that steps through the changes and on to the
//! chat's other files. A Markdown file can also be edited in place; what is
//! typed is written to the file as it is typed. Web pages, SVG pictures,
//! PDFs, diagrams, tables and notebooks are drawn as they look, in a web
//! view (see `rendered` and `web_view`), with their source a click away.

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use futures::channel::mpsc::unbounded;
use futures::StreamExt;
use gpui::{
    actions, canvas, combine_highlights, div, img, list, point, prelude::*, size,
    uniform_list, AnyElement, App, Bounds, ClipboardItem, Context, DispatchPhase,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    HighlightStyle, Hsla, KeyBinding, KeyDownEvent, ListAlignment,
    ListHorizontalSizingBehavior, ListOffset, ListState, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Point, Rgba, ScrollStrategy,
    SharedString, StyledText, Subscription, Task, UTF16Selection, UnderlineStyle,
    UniformListScrollHandle, WeakEntity, Window,
};
use syntect::easy::HighlightLines;
use syntect::highlighting::Theme;
use syntect::parsing::SyntaxSet;

use crate::agent::review::{self, FileEdits};
use crate::agent::attachments::Quote;
use crate::agent::{style, AgentView};
use crate::assets::icon;
use crate::diff::{self, Baseline, Diff, RowKind};
use crate::editor::{self, Buffer, Edited, Motion, Reach, Typed};
use crate::definition;
use crate::diagrams;
use crate::file_search;
use crate::find::{self, FindBar, FindEvent, Found, MatchReveal};
use crate::links::{self, LinkTarget};
use crate::markdown::{self, Target};
use crate::platform::keys;
use crate::rendered::{self, PageColors, Site};
use crate::scale::{self, px};
use crate::selection::{self, Place, Selection};
use crate::terminal;
use crate::theme;
use crate::web_view::{self, EditCommand, PageEvent, Surface};
use crate::wrap::{self, Wraps};

actions!(
    file_view,
    [
        SelectAll,
        Cut,
        Undo,
        Redo,
        Save,
        ToggleWrap,
        FindReplace,
        MoveLineUp,
        MoveLineDown,
        CopyLineUp,
        CopyLineDown,
        DeleteLine,
        InsertLineBelow,
        InsertLineAbove,
        ToggleComment,
        GoToDefinition,
    ]
);

pub fn bind_keys(cx: &mut App) {
    let ctx = Some("FileView");
    cx.bind_keys([
        // The same Copy and Paste the Edit menu offers.
        KeyBinding::new(keys("cmd-c", "ctrl-c"), terminal::Copy, ctx),
        KeyBinding::new(keys("cmd-v", "ctrl-v"), terminal::Paste, ctx),
        KeyBinding::new(keys("cmd-a", "ctrl-a"), SelectAll, ctx),
        KeyBinding::new(keys("cmd-x", "ctrl-x"), Cut, ctx),
        KeyBinding::new(keys("cmd-z", "ctrl-z"), Undo, ctx),
        KeyBinding::new(keys("cmd-shift-z", "ctrl-shift-z"), Redo, ctx),
        KeyBinding::new(keys("cmd-s", "ctrl-s"), Save, ctx),
        // As in VS Code.
        KeyBinding::new("alt-z", ToggleWrap, ctx),
        KeyBinding::new(keys("alt-cmd-f", "ctrl-h"), FindReplace, ctx),
        KeyBinding::new("alt-up", MoveLineUp, ctx),
        KeyBinding::new("alt-down", MoveLineDown, ctx),
        KeyBinding::new("shift-alt-up", CopyLineUp, ctx),
        KeyBinding::new("shift-alt-down", CopyLineDown, ctx),
        KeyBinding::new(keys("cmd-shift-k", "ctrl-shift-k"), DeleteLine, ctx),
        KeyBinding::new(keys("cmd-enter", "ctrl-enter"), InsertLineBelow, ctx),
        KeyBinding::new(keys("cmd-shift-enter", "ctrl-shift-enter"), InsertLineAbove, ctx),
        KeyBinding::new(keys("cmd-/", "ctrl-/"), ToggleComment, ctx),
        KeyBinding::new("f12", GoToDefinition, ctx),
    ]);
    if !cfg!(target_os = "macos") {
        cx.bind_keys([KeyBinding::new("ctrl-y", Redo, ctx)]);
    }
}

const MAX_FILE_BYTES: u64 = 24 * 1024 * 1024;
const MAX_LINE_CHARS: usize = 3000;
const MAX_HIGHLIGHT_LINES: usize = 40_000;
const HIGHLIGHT_CHUNK: usize = 400;
const LINE_HEIGHT: f32 = 19.;
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "svg"];
const MARKDOWN_EXTENSIONS: &[&str] = &["md", "markdown", "mdown", "mkd", "mdx"];
/// Files of prose besides Markdown, whose long lines wrap when they open.
const PROSE_EXTENSIONS: &[&str] = &["txt", "text", "rst", "adoc", "asciidoc", "org"];
/// Room left after the end of the text before a long line wraps.
const WRAP_MARGIN: f32 = 24.;
/// A Markdown file bigger than this opens as its source; the formatted
/// page lays out all of it at once.
const MAX_PREVIEW_BYTES: u64 = 1024 * 1024;
/// Code blocks longer than this are left uncolored.
const MAX_CODE_BLOCK_BYTES: usize = 256 * 1024;
/// A Markdown file no bigger than this can be edited here.
const MAX_EDIT_BYTES: usize = 1024 * 1024;
/// And with no line longer: the editor draws each line whole.
const MAX_EDIT_LINE: usize = 20_000;
/// How long after the last key what was typed is written to the file.
const SAVE_DELAY: Duration = Duration::from_millis(400);
/// Shown when the file and the typing changed the same words at once.
const EDIT_LOST: &str = "The file changed as you typed; your last edit was dropped";

pub enum FileViewEvent {
    /// A link in the file points at this file or folder.
    OpenPath(PathBuf),
    /// Open this file at this line (counted from 1): a path or a
    /// definition `⌘`-clicked in the file.
    OpenAt(PathBuf, u32),
    /// The file's path, above its content, was right-clicked here.
    PathMenu(gpui::Point<Pixels>),
    LinkMenu(gpui::Point<Pixels>, links::MenuLink),
    /// Go on to another file the chat being looked over changed, at its
    /// first change, or at its `last`.
    ReviewStep { path: PathBuf, last: bool },
}

/// Which change of a file to go to when it is first looked over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewStart {
    First,
    Last,
}

/// A chat whose changes to this file are being looked over.
struct Review {
    chat: WeakEntity<AgentView>,
    /// The files the chat changed, as last heard.
    files: Vec<PathBuf>,
    /// What the chat did to this file, as last heard.
    edits: FileEdits,
    /// How many changes the chat had made then, to notice another.
    seen: usize,
    /// This tab was opened to look over the chat's changes, so going on
    /// to another file can take its place.
    own_tab: bool,
    /// The change to go to once the file has been compared.
    start: Option<ReviewStart>,
    _watch: Subscription,
}

type LineHighlights = Arc<[(Range<usize>, Hsla)]>;
type Lines = Arc<Vec<SharedString>>;

/// How the file differs from its baseline.
struct Changes {
    base: Lines,
    diff: Diff,
    /// The widest row of the unified view, for horizontal scrolling.
    longest_row: usize,
    /// For rows whose line replaced another, the words that changed.
    words: std::collections::HashMap<usize, Vec<Range<usize>>>,
}

struct TextContent {
    lines: Lines,
    highlights: Vec<Option<LineHighlights>>,
    longest: usize,
    changes: Option<Changes>,
    /// The text the file is compared against, to compare it again when it
    /// is edited.
    base: Option<Lines>,
    /// What the file is compared against, shown beside the path.
    baseline_note: Option<&'static str>,
}

enum Content {
    Loading,
    Text(TextContent),
    Image,
    /// A file that is only ever drawn as a page, such as a PDF.
    Page,
    Message(SharedString),
}

enum Loaded {
    Text {
        lines: Vec<SharedString>,
        longest: usize,
        /// The file's own text, when it can be edited here.
        raw: Option<String>,
    },
    Image,
    Page,
    Message(SharedString),
}

/// Everything read from disk for one (re)load, gathered off the UI thread.
struct Snapshot {
    loaded: Loaded,
    mtime: Option<SystemTime>,
    changes: Option<Changes>,
    base: Option<Lines>,
    baseline_note: Option<&'static str>,
    in_repository: bool,
    git_watch: Option<PathBuf>,
    git_stamp: Option<SystemTime>,
}

/// What the pointer is over while `⌘` is held: underlined, and gone to
/// when clicked, as in VS Code.
#[derive(Clone, Debug, PartialEq)]
struct Pointed {
    /// The row of the source it is on, and its bytes there, as drawn.
    row: usize,
    range: Range<usize>,
    target: Goes,
}

#[derive(Clone, Debug, PartialEq)]
enum Goes {
    Link(LinkTarget),
    /// A name, to go to where it is defined: on a line of the file,
    /// counted from 0, at a byte of it as drawn.
    Definition { name: String, line: usize, at: usize },
}

/// A file drawn as it looks, in a web view.
struct WebPage {
    site: Arc<Site>,
    /// `None` when the page could not be opened, and `problem` says why.
    surface: Option<Surface>,
    problem: Option<SharedString>,
    /// The theme the page was made in.
    theme: usize,
    /// Whether the files the page was made from are being looked at.
    checking: bool,
    _events: Task<()>,
    _keyboard: [Subscription; 2],
}

pub struct FileView {
    path: PathBuf,
    /// The workspace's folder, the top of the site a page is shown from.
    root: PathBuf,
    /// Shown above the content; relative to the workspace when possible.
    display_path: SharedString,
    focus_handle: FocusHandle,
    content: Content,
    scroll: UniformListScrollHandle,
    /// Zero-based line (of the current file) to highlight.
    highlighted_line: Option<usize>,
    pending_scroll: Option<usize>,
    /// Show removed lines inline. Off shows the plain file with change marks.
    show_diff: bool,
    hunk_cursor: Option<usize>,
    /// The text when the view first loaded: the baseline outside git.
    opened: Option<Lines>,
    /// A chat whose changes to the file are being looked over.
    review: Option<Review>,
    mtime: Option<SystemTime>,
    git_watch: Option<PathBuf>,
    git_stamp: Option<SystemTime>,
    checking: bool,
    /// The theme the current highlights were computed for.
    highlight_theme: usize,
    cancel_highlight: Arc<AtomicBool>,
    find_bar: Entity<FindBar>,
    find_open: bool,
    /// Every match of the find query: its line and byte range, in order.
    find_matches: Vec<(usize, Range<usize>)>,
    /// The same on the formatted page of a Markdown file, while that is
    /// what was searched: where each match starts and ends on the page.
    page_matches: Vec<Range<Place>>,
    find_current: Option<usize>,
    /// The matches were looked for on the formatted page, not the source.
    find_in_page: bool,
    /// How many diagram answers had come in when the page was searched: a
    /// diagram drawn since then no longer shows its code.
    find_answers: u64,
    page_reveal: MatchReveal,
    /// Measured while drawing, to bring a match on a long line into view.
    gutter_width: Pixels,
    char_width: Pixels,
    /// How much larger than normal the text is drawn; 1 is normal.
    zoom: f32,
    /// The app's scale when the view was last drawn, which the scroll
    /// position was worked out at.
    scale: f32,
    /// Device pixels to a point on the window's screen, once drawn there.
    /// Rows are laid out on whole device pixels.
    pixels_per_point: Option<f32>,
    /// Whether this is a Markdown file, which can be shown formatted.
    is_markdown: bool,
    /// Show the formatted page rather than the source.
    preview: bool,
    /// The file read as Markdown, once that is done.
    markdown: Option<markdown::Document>,
    /// The formatted page: one row for each top-level block.
    page: ListState,
    /// What the file is drawn as in a web view, when this system has one.
    page_kind: Option<rendered::Kind>,
    /// That drawing, once it has been shown.
    web: Option<WebPage>,
    /// The text selected with the mouse, in whichever of the page and the
    /// source is showing.
    selection: Selection,
    /// Long lines of the source wrap at the width of the view.
    wrap: bool,
    /// The rows on screen that the source's rows wrap onto, while they do
    /// and the width is known.
    wraps: Option<Wraps>,
    /// The source's rows changed since `wraps` was worked out.
    wraps_stale: bool,
    /// How wide the text's part of the view was when last drawn.
    body_width: Pixels,
    /// A scroll waiting for the rows on screen to be known: to a row of the
    /// source, the part of it with a given byte, and where in the view.
    row_scroll: Option<(usize, usize, ScrollStrategy)>,
    /// The cursor's place after going up or down wrapped rows, and the
    /// column it keeps to while it goes on doing that.
    wrap_goal: Option<(usize, usize)>,
    /// The file's own text, when it can be edited here.
    buffer: Option<Buffer>,
    /// That text as it was last read from the file or written to it.
    saved: String,
    /// The file's modification time and size at that moment.
    stamp: Option<(SystemTime, u64)>,
    /// What was typed has yet to be written to the file.
    unsaved: bool,
    /// Why the file could not be written, or what became of an edit.
    save_note: Option<SharedString>,
    /// What became of the last `⌘`-click or `F12`, when it went nowhere.
    nav_note: Option<SharedString>,
    /// What `⌘` held over the text points at, and the place of the
    /// character it was worked out for.
    pointed: Option<Pointed>,
    pointed_place: Option<Place>,
    /// Looking for a definition, until it is found or given up.
    stop_definition: Arc<AtomicBool>,
    _definition: Option<Task<()>>,
    /// The text has a cursor in it: it was clicked in, or Edit was.
    cursor: bool,
    /// Bring the cursor into view when the text is next drawn.
    reveal_cursor: bool,
    /// The formatted page was read before the last edit.
    page_stale: bool,
    /// The line of the source to show the page at, once it has been read.
    page_line: Option<usize>,
    /// Where to scroll the page once the block there has been measured:
    /// the block, how far through it, and how many frames are left to try.
    page_place: Option<(usize, f32, u8)>,
    _load: Option<Task<()>>,
    _highlight: Option<Task<()>>,
    _markdown: Option<Task<()>>,
    _save: Option<Task<()>>,
}

impl EventEmitter<FileViewEvent> for FileView {}

impl Focusable for FileView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Drop for FileView {
    fn drop(&mut self) {
        self.cancel_highlight.store(true, Ordering::Relaxed);
        // A tab closed within a moment of typing still keeps what was typed.
        self.flush();
    }
}

fn syntaxes() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(two_face::syntax::extra_newlines)
}

/// Builds a syntect theme from a color theme's own token colors.
fn custom_syntax_theme(colors: &theme::SyntaxColors, text: u32) -> Theme {
    use std::str::FromStr;
    use syntect::highlighting::{Color, ScopeSelectors, StyleModifier, ThemeItem, ThemeSettings};
    let color = |hex: u32| Color {
        r: (hex >> 16) as u8,
        g: (hex >> 8) as u8,
        b: hex as u8,
        a: 0xff,
    };
    // Later rules win over earlier ones of the same specificity.
    let rules = [
        ("comment, punctuation.definition.comment", colors.comment),
        ("string", colors.string),
        ("constant.numeric", colors.number),
        (
            "constant.language, constant.character.escape, constant.other",
            colors.constant,
        ),
        ("keyword, storage", colors.keyword),
        ("keyword.operator", colors.operator),
        (
            "entity.name.function, support.function, variable.function",
            colors.function,
        ),
        (
            "entity.name.type, entity.name.class, entity.name.struct, entity.name.enum, \
             entity.name.trait, support.type, support.class, entity.other.inherited-class",
            colors.type_name,
        ),
        ("entity.name.tag", colors.tag),
        ("entity.other.attribute-name", colors.attribute),
    ];
    Theme {
        name: None,
        author: None,
        settings: ThemeSettings {
            // Unmatched text reports this color, which marks it as plain.
            foreground: Some(color(text)),
            ..ThemeSettings::default()
        },
        scopes: rules
            .into_iter()
            .filter_map(|(selector, hex)| {
                Some(ThemeItem {
                    scope: ScopeSelectors::from_str(selector).ok()?,
                    style: StyleModifier {
                        foreground: Some(color(hex)),
                        background: None,
                        font_style: None,
                    },
                })
            })
            .collect(),
    }
}

/// The syntect theme that goes with the active color theme.
fn syntax_theme() -> &'static Theme {
    use two_face::theme::EmbeddedThemeName as Name;
    static BUNDLED: OnceLock<two_face::theme::EmbeddedLazyThemeSet> = OnceLock::new();
    static CUSTOM: OnceLock<std::sync::Mutex<std::collections::HashMap<usize, &'static Theme>>> =
        OnceLock::new();
    let bundled = |name: Name| BUNDLED.get_or_init(two_face::theme::extra).get(name);
    match theme::active().syntax {
        theme::Syntax::OneHalfDark => bundled(Name::OneHalfDark),
        theme::Syntax::TwoDark => bundled(Name::TwoDark),
        theme::Syntax::CatppuccinMocha => bundled(Name::CatppuccinMocha),
        theme::Syntax::GruvboxDark => bundled(Name::GruvboxDark),
        theme::Syntax::Nord => bundled(Name::Nord),
        theme::Syntax::Github => bundled(Name::Github),
        theme::Syntax::CatppuccinLatte => bundled(Name::CatppuccinLatte),
        theme::Syntax::Dracula => bundled(Name::Dracula),
        theme::Syntax::SolarizedDark => bundled(Name::SolarizedDark),
        theme::Syntax::SolarizedLight => bundled(Name::SolarizedLight),
        theme::Syntax::Custom(colors) => {
            // Built once per theme and kept for the life of the app.
            let mut built = CUSTOM
                .get_or_init(Default::default)
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            built.entry(theme::active_index()).or_insert_with(|| {
                Box::leak(Box::new(custom_syntax_theme(colors, theme::term_fg())))
            })
        }
    }
}

fn rgba(color: syntect::highlighting::Color) -> Rgba {
    Rgba {
        r: color.r as f32 / 255.,
        g: color.g as f32 / 255.,
        b: color.b as f32 / 255.,
        a: 1.,
    }
}

/// Colors for a block of code in a named language, as byte ranges of it.
pub fn highlight_code(language: &str, text: &str) -> Vec<(Range<usize>, Hsla)> {
    let mut spans: Vec<(Range<usize>, Hsla)> = Vec::new();
    let set = syntaxes();
    let syntax = set
        .find_syntax_by_token(language)
        .filter(|syntax| syntax.name != "Plain Text");
    let Some(syntax) = syntax.filter(|_| !language.is_empty() && text.len() <= MAX_CODE_BLOCK_BYTES)
    else {
        return spans;
    };
    let syntax_theme = syntax_theme();
    let default_color = syntax_theme.settings.foreground.map(rgba);
    let mut highlighter = HighlightLines::new(syntax, syntax_theme);
    let mut buffer = String::new();
    let mut line_start = 0;
    for line in text.split_inclusive('\n') {
        // The highlighter wants every line to end with a line break.
        buffer.clear();
        buffer.push_str(line);
        if !line.ends_with('\n') {
            buffer.push('\n');
        }
        if let Ok(regions) = highlighter.highlight_line(&buffer, set) {
            let mut offset = line_start;
            for (style, piece) in regions {
                let end = (offset + piece.len()).min(line_start + line.len());
                let color = rgba(style.foreground);
                if end > offset && Some(color) != default_color {
                    let color: Hsla = color.into();
                    match spans.last_mut() {
                        Some((range, last)) if range.end == offset && *last == color => {
                            range.end = end
                        }
                        _ => spans.push((offset..end, color)),
                    }
                }
                offset += piece.len();
            }
        }
        line_start += line.len();
    }
    spans
}

/// What `path` is drawn as in a web view, when this system has one.
fn page_kind(path: &Path) -> Option<rendered::Kind> {
    rendered::Kind::of(path).filter(|_| web_view::SUPPORTED)
}

fn is_markdown(path: &Path) -> bool {
    has_extension(path, MARKDOWN_EXTENSIONS)
}

/// Whether the file is code rather than prose, for how it is edited.
fn is_code(path: &Path) -> bool {
    !is_markdown(path) && !has_extension(path, PROSE_EXTENSIONS)
}

/// How a line is commented out in the file's language: what goes before
/// it, and after it for comments that are closed.
fn comment_marks(path: &Path) -> Option<(&'static str, &'static str)> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if matches!(name.as_str(), "dockerfile" | "makefile" | "gnumakefile" | ".gitignore" | ".env")
        || name.starts_with(".env.")
        || name.starts_with("dockerfile.")
    {
        return Some(("#", ""));
    }
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())?;
    Some(match extension.as_str() {
        "rs" | "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" | "c" | "h" | "cc"
        | "cpp" | "cxx" | "hpp" | "hh" | "cs" | "java" | "kt" | "kts" | "swift" | "go"
        | "scala" | "dart" | "php" | "groovy" | "gradle" | "zig" | "proto" | "jsonc"
        | "json5" | "sol" | "scss" | "less" | "glsl" | "wgsl" | "hlsl" | "metal" | "m"
        | "mm" | "fs" | "fsx" | "v" | "d" | "graphql" | "gql" | "prisma" => ("//", ""),
        "py" | "pyi" | "rb" | "sh" | "bash" | "zsh" | "fish" | "yaml" | "yml" | "toml"
        | "pl" | "pm" | "r" | "ps1" | "psm1" | "conf" | "cfg" | "cmake" | "tf" | "hcl"
        | "nix" | "ex" | "exs" | "jl" | "mk" | "gitignore" | "dockerignore" | "env"
        | "properties" | "nim" | "cr" | "coffee" | "tcl" | "awk" => ("#", ""),
        "sql" | "lua" | "hs" | "elm" | "ada" | "adb" | "ads" => ("--", ""),
        "clj" | "cljs" | "cljc" | "edn" | "lisp" | "el" | "scm" | "rkt" | "ini" | "asm"
        | "s" => (";", ""),
        "tex" | "sty" | "cls" | "erl" | "hrl" => ("%", ""),
        "vim" => ("\"", ""),
        "bat" | "cmd" => ("REM", ""),
        "html" | "htm" | "xhtml" | "xml" | "svg" | "vue" | "svelte" | "md" | "markdown"
        | "mdx" | "plist" | "xaml" | "csproj" => ("<!--", "-->"),
        "css" => ("/*", "*/"),
        _ => return None,
    })
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension().is_some_and(|extension| {
        extensions.contains(&extension.to_string_lossy().to_lowercase().as_str())
    })
}

/// The text of each row of the source: the lines of the file and, among
/// inline changes, the lines removed from it.
fn row_texts<'a>(
    text: &'a TextContent,
    changes: Option<&'a Changes>,
) -> Box<dyn Iterator<Item = &'a str> + 'a> {
    match changes {
        Some(changes) => Box::new(changes.diff.rows.iter().map(move |row| {
            let index = row.index as usize;
            let line = match row.kind {
                RowKind::Removed => changes.base.get(index),
                _ => text.lines.get(index),
            };
            line.map_or("", |line| &line[..])
        })),
        None => Box::new(text.lines.iter().map(|line| &line[..])),
    }
}

/// Where a file opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opening {
    /// As a tab: text, and the pictures the viewer can show.
    Here,
    /// In whatever program the system opens such a file with.
    System,
    /// Shown in the file manager: "opening" a program would run it.
    Reveal,
}

/// Files the system runs rather than shows, which their bytes do not
/// give away.
const RUNNABLE_EXTENSIONS: &[&str] = &["msi", "msp", "lnk", "pif", "jar", "appref-ms"];

/// Decides where a file opens from its extension (lowercase) and its
/// first bytes.
fn opening(extension: &str, head: &[u8]) -> Opening {
    if IMAGE_EXTENSIONS.contains(&extension) || !head.contains(&0) {
        return Opening::Here;
    }
    // Drawn as a page where there are pages.
    if web_view::SUPPORTED && extension == "pdf" {
        return Opening::Here;
    }
    // Compiled programs and libraries: Windows, Linux, and the Mac's
    // several byte orders.
    const PROGRAMS: &[&[u8]] = &[
        b"MZ",
        b"\x7fELF",
        b"\xfe\xed\xfa\xce",
        b"\xfe\xed\xfa\xcf",
        b"\xce\xfa\xed\xfe",
        b"\xcf\xfa\xed\xfe",
        b"\xca\xfe\xba\xbe",
        b"\xbe\xba\xfe\xca",
    ];
    let program = PROGRAMS.iter().any(|magic| head.starts_with(magic))
        || RUNNABLE_EXTENSIONS.contains(&extension);
    if program {
        Opening::Reveal
    } else {
        Opening::System
    }
}

/// Where `path` opens: here when the viewer can show it, otherwise in the
/// program the system has for it. Reads the start of the file.
pub fn opening_for(path: &Path) -> Opening {
    use std::io::Read as _;
    let mut head = Vec::new();
    let read = fs::File::open(path).and_then(|file| file.take(8192).read_to_end(&mut head));
    if read.is_err() {
        // The viewer says what went wrong.
        return Opening::Here;
    }
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    opening(&extension, &head)
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|meta| meta.modified()).ok()
}

/// When a file was last written and how big it is: enough to tell that
/// something else has written to it since.
fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// The text of a file that can be edited here, as in VS Code: text the
/// user may write to, in UTF-8, and small enough to work on whole.
fn editable_text(meta: &fs::Metadata, bytes: &[u8]) -> Option<String> {
    if meta.permissions().readonly() || bytes.len() > MAX_EDIT_BYTES {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    text.split('\n')
        .all(|line| line.len() <= MAX_EDIT_LINE)
        .then(|| text.to_string())
}

/// The longest of `lines`.
fn longest_of(lines: &[SharedString]) -> usize {
    let mut longest = 0;
    for (index, line) in lines.iter().enumerate() {
        if line.len() > lines[longest].len() {
            longest = index;
        }
    }
    longest
}

/// Colors worked out for a line, made to fit the line as it is now.
fn fit_spans(spans: &[(Range<usize>, Hsla)], line: &str) -> LineHighlights {
    spans
        .iter()
        .filter_map(|(range, color)| {
            let range = range.start.min(line.len())..range.end.min(line.len());
            let whole = line.is_char_boundary(range.start) && line.is_char_boundary(range.end);
            (whole && !range.is_empty()).then_some((range, *color))
        })
        .collect()
}

/// Splits file bytes into display lines, each cut off after `limit`
/// characters, and finds the longest. `None` for binary data.
fn text_lines(bytes: &[u8], limit: usize) -> Option<(Vec<SharedString>, usize)> {
    if bytes.iter().take(8192).any(|&byte| byte == 0) {
        return None;
    }
    let text = String::from_utf8_lossy(bytes);
    let mut longest = 0;
    let mut longest_len = 0;
    let mut lines: Vec<SharedString> = Vec::new();
    for (index, raw) in text.split('\n').enumerate() {
        let line = shown_line(raw.strip_suffix('\r').unwrap_or(raw), limit);
        if line.len() > longest_len {
            longest_len = line.len();
            longest = index;
        }
        lines.push(line.into());
    }
    // A trailing newline is not an extra empty line.
    if lines.len() > 1 && lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
        longest = longest.min(lines.len() - 1);
    }
    Some((lines, longest))
}

fn load(path: &Path) -> (Loaded, Option<SystemTime>) {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) => {
            return (
                Loaded::Message(format!("Cannot open file: {error}").into()),
                None,
            )
        }
    };
    let mtime = meta.modified().ok();
    if meta.is_dir() {
        return (Loaded::Message("This is a folder.".into()), mtime);
    }
    let extension = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    // An SVG picture is text, shown as a page as well as its source where
    // there are pages.
    if IMAGE_EXTENSIONS.contains(&extension.as_str()) && !(web_view::SUPPORTED && extension == "svg")
    {
        return (Loaded::Image, mtime);
    }
    if page_kind(path).is_some_and(|kind| !kind.has_source()) {
        return (Loaded::Page, mtime);
    }
    if meta.len() > MAX_FILE_BYTES {
        let megabytes = meta.len() as f64 / (1024. * 1024.);
        return (
            Loaded::Message(format!("File is too large to preview ({megabytes:.0} MB).").into()),
            mtime,
        );
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            return (
                Loaded::Message(format!("Cannot read file: {error}").into()),
                mtime,
            )
        }
    };
    // A file being edited is drawn as it is, however long its lines.
    let raw = editable_text(&meta, &bytes);
    let limit = if raw.is_some() {
        usize::MAX
    } else {
        MAX_LINE_CHARS
    };
    match text_lines(&bytes, limit) {
        Some((lines, longest)) => (
            Loaded::Text {
                lines,
                longest,
                raw,
            },
            mtime,
        ),
        None => (Loaded::Message("Binary file — no preview.".into()), mtime),
    }
}

/// Diffs `lines` against `base`. `None` when nothing changed.
fn changes_against(base: Lines, lines: &[SharedString], longest: usize) -> Option<Changes> {
    let diff = diff::diff_lines(&base, lines)?;
    let mut longest_row = diff.row_of_line.get(longest).copied().unwrap_or(0) as usize;
    let mut longest_len = lines.get(longest).map_or(0, |line| line.len());
    for (row_index, row) in diff.rows.iter().enumerate() {
        if row.kind == RowKind::Removed {
            let len = base[row.index as usize].len();
            if len > longest_len {
                longest_len = len;
                longest_row = row_index;
            }
        }
    }
    let words = diff::changed_parts(&diff, &base, lines);
    Some(Changes {
        base,
        diff,
        longest_row,
        words,
    })
}

/// Reads the file and works out what changed. `opened` is the text from when
/// the view first loaded, used as the baseline for files outside git;
/// `edits`, what a chat being looked over did to it, which make the
/// baseline the file before that chat when it can be worked out.
fn snapshot(path: &Path, opened: Option<Lines>, edits: Option<FileEdits>) -> Snapshot {
    let (loaded, mtime) = load(path);
    let mut snapshot = Snapshot {
        loaded,
        mtime,
        changes: None,
        base: None,
        baseline_note: None,
        in_repository: false,
        git_watch: None,
        git_stamp: None,
    };
    let Loaded::Text {
        lines,
        longest,
        raw,
    } = &snapshot.loaded
    else {
        return snapshot;
    };
    // Compared line for line, so both are cut off at the same length.
    let limit = if raw.is_some() {
        usize::MAX
    } else {
        MAX_LINE_CHARS
    };

    let git = diff::git_state(path);
    snapshot.git_stamp = git.watch.as_deref().and_then(file_mtime);
    snapshot.git_watch = git.watch;
    snapshot.in_repository = git.baseline != Baseline::NoRepository;
    let before_chat = edits.and_then(|edits| {
        // Claude Code says what the file held; Codex's changes are taken
        // back out of the file as it is now.
        let now = match edits.original {
            Some(_) => String::new(),
            None => String::from_utf8_lossy(&fs::read(path).ok()?).into_owned(),
        };
        review::before(&now, &edits)
    });
    let base = match git.baseline {
        _ if before_chat.is_some() => {
            snapshot.baseline_note = Some("vs before this chat");
            let before = before_chat.unwrap_or_default();
            if before.is_empty() {
                // The chat created the file.
                Some(Arc::new(Vec::new()))
            } else {
                text_lines(before.as_bytes(), limit).map(|(base, _)| Arc::new(base))
            }
        }
        Baseline::Head(bytes) => {
            snapshot.baseline_note = Some("vs last commit");
            (bytes.len() as u64 <= MAX_FILE_BYTES)
                .then(|| text_lines(&bytes, limit))
                .flatten()
                .map(|(base, _)| Arc::new(base))
        }
        Baseline::Untracked => {
            snapshot.baseline_note = Some("not committed yet");
            None
        }
        Baseline::NoRepository => {
            if opened.is_some() {
                snapshot.baseline_note = Some("since opened");
            }
            opened
        }
    };
    snapshot.changes = base
        .clone()
        .and_then(|base| changes_against(base, lines, *longest));
    snapshot.base = base;
    snapshot
}

/// Expands tabs and bounds pathological line lengths (minified bundles).
#[cfg(test)]
fn prepare_line(raw: &str) -> String {
    shown_line(raw, MAX_LINE_CHARS)
}

/// A line as it is drawn: tabs spread out to their stops, and nothing past
/// `limit` characters.
fn shown_line(raw: &str, limit: usize) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut column = 0;
    for c in raw.chars() {
        if column >= limit {
            out.push('…');
            break;
        }
        if c == '\t' {
            let width = 4 - column % 4;
            out.extend(std::iter::repeat_n(' ', width));
            column += width;
        } else if c.is_control() {
            out.push(' ');
            column += 1;
        } else {
            out.push(c);
            column += 1;
        }
    }
    out
}

/// Highlights `lines` in chunks so the first screens color in quickly.
fn highlight_lines(
    path: &Path,
    lines: &[SharedString],
    cancel: &AtomicBool,
    mut emit: impl FnMut(usize, Vec<LineHighlights>),
) {
    let set = syntaxes();
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let extension = path
        .extension()
        .map(|ext| ext.to_string_lossy().into_owned())
        .unwrap_or_default();
    let syntax = set
        .find_syntax_by_extension(&name)
        .or_else(|| set.find_syntax_by_extension(&extension))
        .or_else(|| {
            lines
                .first()
                .and_then(|line| set.find_syntax_by_first_line(line))
        });
    let Some(syntax) = syntax else { return };
    if syntax.name == "Plain Text" {
        return;
    }

    let syntax_theme = syntax_theme();
    let mut highlighter = HighlightLines::new(syntax, syntax_theme);
    // Text in the syntax theme's plain color takes the UI text color instead.
    let default_color = syntax_theme.settings.foreground.map(|color| Rgba {
        r: color.r as f32 / 255.,
        g: color.g as f32 / 255.,
        b: color.b as f32 / 255.,
        a: 1.,
    });
    let mut buffer = String::new();
    let limit = lines.len().min(MAX_HIGHLIGHT_LINES);
    let mut start = 0;
    while start < limit {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let end = (start + HIGHLIGHT_CHUNK).min(limit);
        let mut chunk = Vec::with_capacity(end - start);
        for line in &lines[start..end] {
            buffer.clear();
            buffer.push_str(line);
            buffer.push('\n');
            let mut spans: Vec<(Range<usize>, Hsla)> = Vec::new();
            if let Ok(regions) = highlighter.highlight_line(&buffer, set) {
                let mut offset = 0;
                for (style, text) in regions {
                    let len = text.len();
                    let span_end = (offset + len).min(line.len());
                    let color = Rgba {
                        r: style.foreground.r as f32 / 255.,
                        g: style.foreground.g as f32 / 255.,
                        b: style.foreground.b as f32 / 255.,
                        a: 1.,
                    };
                    if span_end > offset && Some(color) != default_color {
                        let color: Hsla = color.into();
                        match spans.last_mut() {
                            Some((range, last)) if range.end == offset && *last == color => {
                                range.end = span_end
                            }
                            _ => spans.push((offset..span_end, color)),
                        }
                    }
                    offset += len;
                }
            }
            chunk.push(spans.into());
        }
        emit(start, chunk);
        start = end;
    }
}

impl FileView {
    pub fn new(path: PathBuf, root: &Path, line: Option<u32>, cx: &mut Context<Self>) -> Self {
        let display_path = path
            .strip_prefix(root)
            .map(|relative| relative.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.to_string_lossy().into_owned());
        let focus_handle = cx.focus_handle();
        let find_bar = cx.new(|cx| FindBar::new(focus_handle.clone(), false, cx));
        cx.subscribe(&find_bar, Self::on_find_event).detach();
        let is_markdown = is_markdown(&path);
        let small = fs::metadata(&path).is_ok_and(|meta| meta.len() <= MAX_PREVIEW_BYTES);
        let page_kind = page_kind(&path);
        let wrap = is_markdown || has_extension(&path, PROSE_EXTENSIONS);
        let mut this = Self {
            wrap,
            wraps: None,
            wraps_stale: false,
            body_width: px(0.),
            row_scroll: None,
            wrap_goal: None,
            is_markdown,
            // A file that can be drawn opens drawn.
            preview: (is_markdown && small) || page_kind.is_some(),
            markdown: None,
            page: ListState::new(0, ListAlignment::Top, px(600.)),
            page_kind,
            web: None,
            root: root.to_path_buf(),
            selection: Selection::default(),
            buffer: None,
            saved: String::new(),
            stamp: None,
            unsaved: false,
            save_note: None,
            nav_note: None,
            pointed: None,
            pointed_place: None,
            stop_definition: Arc::new(AtomicBool::new(false)),
            _definition: None,
            cursor: false,
            reveal_cursor: false,
            page_stale: false,
            page_line: None,
            page_place: None,
            _save: None,
            _markdown: None,
            path,
            display_path: display_path.into(),
            focus_handle,
            content: Content::Loading,
            scroll: UniformListScrollHandle::new(),
            highlighted_line: None,
            pending_scroll: None,
            show_diff: true,
            hunk_cursor: None,
            opened: None,
            review: None,
            mtime: None,
            git_watch: None,
            git_stamp: None,
            checking: false,
            highlight_theme: theme::active_index(),
            cancel_highlight: Arc::new(AtomicBool::new(false)),
            find_bar,
            find_open: false,
            find_matches: Vec::new(),
            page_matches: Vec::new(),
            find_current: None,
            find_in_page: false,
            find_answers: 0,
            page_reveal: MatchReveal::default(),
            gutter_width: px(0.),
            char_width: px(7.5),
            zoom: 1.,
            scale: scale::get(),
            pixels_per_point: None,
            _load: None,
            _highlight: None,
        };
        this.go_to_line(line, cx);
        this.reload(cx);
        // Quitting within a moment of typing still keeps what was typed.
        cx.on_app_quit(|this, _| {
            this.flush();
            async {}
        })
        .detach();
        this
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// Draws the text larger or smaller, keeping the same part of the
    /// file at the top of the view.
    pub fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        if self.zoom == zoom {
            return;
        }
        self.resize_text(|this| this.zoom = zoom);
        cx.notify();
    }

    /// Changes how big the text is drawn (its zoom or the app's scale),
    /// keeping the same part of the file at the top of the view.
    fn resize_text(&mut self, change: impl FnOnce(&mut Self)) {
        let top = self.top_row();
        change(self);
        // The source's rows are all one height, so the offset follows.
        let handle = self.scroll.0.borrow().base_handle.clone();
        let offset = handle.offset();
        handle.set_offset(point(offset.x, -gpui::px(top as f32 * self.line_height())));
        // The page's rows have to be measured again.
        let top = self.page.logical_scroll_top();
        self.page.reset(self.page.item_count());
        self.page.scroll_to(top);
    }

    /// The height of a row of the source on screen, at the current zoom and
    /// the scale the view was last drawn at. Lengths worked out from it are
    /// on screen already, so they go through `gpui::px`.
    fn line_height(&self) -> f32 {
        let height = LINE_HEIGHT * self.zoom * self.scale;
        // Layout rounds each row to the pixel grid; at 110% a row of 20.9
        // points is drawn 21 high, and offsets worked out from 20.9 would
        // drift a row every twenty.
        match self.pixels_per_point {
            Some(pixels) => (height * pixels).round() / pixels,
            None => height,
        }
    }

    pub fn title(&self) -> SharedString {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.to_string_lossy().into_owned())
            .into()
    }

    /// The changes being shown inline, if the unified view is on.
    fn shown_changes(&self) -> Option<&Changes> {
        match &self.content {
            Content::Text(text) if self.show_diff => text.changes.as_ref(),
            _ => None,
        }
    }

    /// The list row that displays a zero-based line of the current file.
    fn row_for_line(&self, line: usize) -> usize {
        let Content::Text(text) = &self.content else {
            return line;
        };
        let line = line.min(text.lines.len().saturating_sub(1));
        match self.shown_changes() {
            Some(changes) => changes.diff.row_of_line[line] as usize,
            None => line,
        }
    }

    /// The list row currently at the top of the viewport: a row on screen,
    /// which while lines wrap may be part of a row of the source.
    fn top_row(&self) -> usize {
        let offset = self.scroll.0.borrow().base_handle.offset().y;
        (-f32::from(offset) / self.line_height()).max(0.).round() as usize
    }

    /// The row of the source at the top of the viewport.
    fn top_source_row(&self) -> usize {
        self.locate(self.top_row()).0
    }

    // ---- wrapping long lines ---------------------------------------------------

    /// How many rows the source has: the file's lines and, among inline
    /// changes, the lines removed from it.
    fn source_rows(&self) -> usize {
        match (&self.content, self.shown_changes()) {
            (_, Some(changes)) => changes.diff.rows.len(),
            (Content::Text(text), None) => text.lines.len(),
            _ => 0,
        }
    }

    /// The row on screen that part `part` of `row` of the source is on.
    fn screen_row(&self, row: usize, part: usize) -> usize {
        self.wraps
            .as_ref()
            .map_or(row, |wraps| wraps.screen_row(row, part))
    }

    /// The row of the source on row `screen` of the screen, and which of
    /// its parts that is.
    fn locate(&self, screen: usize) -> (usize, usize) {
        self.wraps
            .as_ref()
            .map_or((screen, 0), |wraps| wraps.locate(screen))
    }

    /// `place`, a byte of the part of a row on one row on screen, as a byte
    /// of the whole row.
    fn unwrapped(&self, place: Place) -> Place {
        match &self.wraps {
            Some(wraps) if place.row < wraps.rows() => Place {
                row: place.row,
                piece: 0,
                offset: wraps.start(place.row, place.piece) + place.offset,
            },
            _ => place,
        }
    }

    /// `place`, a byte of a whole row, as a byte of the part of the row
    /// it is drawn in.
    fn wrapped(&self, place: Place) -> Place {
        match &self.wraps {
            Some(wraps) if place.row < wraps.rows() => {
                let piece = wraps.part_at(place.row, place.offset);
                Place {
                    row: place.row,
                    piece,
                    offset: place.offset - wraps.start(place.row, piece),
                }
            }
            _ => place,
        }
    }

    /// The columns long lines wrap at: none unless they wrap, nor before
    /// the view has been drawn and its width is known.
    fn wrap_columns(&self) -> Option<usize> {
        let text = matches!(self.content, Content::Text(_));
        if !self.wrap || !text || self.body_width <= px(0.) || self.char_width <= px(0.) {
            return None;
        }
        let room = self.body_width - self.gutter_width - px(WRAP_MARGIN);
        Some((room / self.char_width).floor().max(1.) as usize)
    }

    /// Breaks the source's rows to fit the width of the view while lines
    /// wrap, or joins them again when they stop. Unless the text itself
    /// changed, the same part of the file stays at the top of the view.
    fn fit_rows(&mut self) {
        let columns = self.wrap_columns();
        let stale = std::mem::take(&mut self.wraps_stale);
        match (&self.wraps, columns) {
            (None, None) => return,
            (Some(wraps), Some(columns))
                if !stale && wraps.columns == columns && wraps.rows() == self.source_rows() =>
            {
                return
            }
            _ => {}
        }
        let top = (!stale).then(|| self.locate(self.top_row()));
        // What the mouse selected in the source was counted in parts of rows.
        let source_showing = !self.previewing() && !self.showing_page();
        let selected = self
            .selection
            .ends()
            .filter(|_| !stale && source_showing && !self.selection.is_dragging())
            .map(|(ends, reversed)| {
                (self.unwrapped(ends.start)..self.unwrapped(ends.end), reversed)
            });
        self.wraps = match (columns, &self.content) {
            (Some(columns), Content::Text(text)) => {
                Some(Wraps::new(columns, row_texts(text, self.shown_changes())))
            }
            _ => None,
        };
        let handle = self.scroll.0.borrow().base_handle.clone();
        let offset = handle.offset();
        // Wrapped lines never run past the right edge to scroll to.
        let x = if self.wraps.is_some() { px(0.) } else { offset.x };
        let y = match top {
            Some((row, part)) => -gpui::px(self.screen_row(row, part) as f32 * self.line_height()),
            None => offset.y,
        };
        handle.set_offset(point(x, y));
        if let Some((ends, reversed)) = selected {
            self.selection
                .set(self.wrapped(ends.start)..self.wrapped(ends.end), reversed);
        }
    }

    /// Scrolls to `row` of the source, to the part of it that holds byte
    /// `offset`, once the rows on screen are known.
    fn scroll_to_row(&mut self, row: usize, offset: usize, strategy: ScrollStrategy) {
        self.row_scroll = Some((row, offset, strategy));
    }

    /// Makes the scroll [`FileView::scroll_to_row`] asked for, once lines
    /// that wrap have been broken to the width of the view.
    fn take_row_scroll(&mut self) {
        let text = matches!(self.content, Content::Text(_));
        let ready = text && (!self.wrap || self.wraps.is_some());
        if !ready {
            return;
        }
        if let Some((row, offset, strategy)) = self.row_scroll.take() {
            let part = self.wraps.as_ref().map_or(0, |wraps| wraps.part_at(row, offset));
            self.scroll
                .scroll_to_item_strict(self.screen_row(row, part), strategy);
        }
    }

    /// Wraps long lines at the width of the view, or stops.
    fn toggle_wrap(&mut self, _: &ToggleWrap, _: &mut Window, cx: &mut Context<Self>) {
        self.wrap = !self.wrap;
        cx.notify();
    }

    /// A triple click on a line that wraps takes the whole line, not just
    /// the row of it clicked.
    fn select_wrapped_line(&mut self) {
        let (Some(wraps), Some((ends, _))) = (&self.wraps, self.selection.ends()) else {
            return;
        };
        let row = ends.start.row;
        let one_row = row >= wraps.rows() || wraps.parts(row) == 1 || ends.end.row != row;
        if self.previewing() || one_row {
            return;
        }
        let Content::Text(text) = &self.content else {
            return;
        };
        let Some(len) = self.row_text(text, row).map(|line| line.len()) else {
            return;
        };
        let line = Place { row, piece: 0, offset: 0 }..Place { row, piece: 0, offset: len };
        let line = self.wrapped(line.start)..self.wrapped(line.end);
        self.selection.set(line, false);
    }

    /// Moves the cursor `rows` rows down the screen, or up for less than
    /// none, while lines wrap: by the rows drawn, keeping to the column it
    /// set out from. False when lines do not wrap, to go by the file's own.
    fn go_rows(&mut self, rows: isize, select: bool) -> bool {
        let Some(head) = self.wrapped_target(rows) else {
            return false;
        };
        let Some(buffer) = self.buffer.as_mut() else {
            return false;
        };
        let (new_head, goal) = head;
        let anchor = if !select {
            new_head
        } else if buffer.reversed() {
            buffer.selection().end
        } else {
            buffer.selection().start
        };
        buffer.select(anchor, new_head);
        self.wrap_goal = Some((buffer.head(), goal));
        true
    }

    /// Where [`FileView::go_rows`] takes the cursor, and the column it
    /// keeps to.
    fn wrapped_target(&self, rows: isize) -> Option<(usize, usize)> {
        let (Some(wraps), Some(buffer), Content::Text(text)) =
            (&self.wraps, &self.buffer, &self.content)
        else {
            return None;
        };
        let head = buffer.head();
        let place = self.place_of(head)?;
        let shown = self.row_text(text, place.row)?;
        let start = wraps.start(place.row, place.piece).min(shown.len());
        let before = shown.get(start..(start + place.offset).min(shown.len()))?;
        let column = wraps.indent(place.row, place.piece) + wrap::columns(before);
        let goal = match self.wrap_goal {
            Some((at, goal)) if at == head => goal,
            _ => column,
        };
        let here = wraps.screen_row(place.row, place.piece);
        let last = wraps.screen_rows().saturating_sub(1);
        let changes = self.shown_changes();
        // A line taken out of the file is no place for the cursor.
        let removed = |screen: usize| {
            changes.is_some_and(|changes| {
                changes
                    .diff
                    .rows
                    .get(wraps.locate(screen).0)
                    .is_some_and(|row| row.kind == RowKind::Removed)
            })
        };
        let mut target = here.saturating_add_signed(rows).min(last);
        while removed(target) {
            // On past them, the way it was going.
            let next = if rows < 0 {
                target.checked_sub(1)
            } else {
                (target < last).then_some(target + 1)
            };
            target = next.unwrap_or(here);
        }
        if target == here {
            // Already on the first or last row: on to the very start or end.
            let at = if rows < 0 { 0 } else { buffer.end() };
            return Some((at, goal));
        }
        let (row, part) = wraps.locate(target);
        let shown = self.row_text(text, row)?;
        let span = wraps.range(row, part, shown.len());
        let along = goal.saturating_sub(wraps.indent(row, part));
        let mut offset = span.start + wrap::offset_at_column(&shown[span.clone()], along);
        // The end of a part that goes on below is drawn at the start of
        // the next one, so stop short of it.
        if span.end < shown.len() && offset >= span.end {
            offset = shown[span.clone()]
                .char_indices()
                .last()
                .map_or(span.start, |(at, _)| span.start + at);
        }
        let at = self.offset_at(Place {
            row,
            piece: 0,
            offset,
        })?;
        Some((at, goal))
    }

    /// Scrolls to and highlights a 1-based line number.
    pub fn go_to_line(&mut self, line: Option<u32>, cx: &mut Context<Self>) {
        let Some(line) = line.filter(|&line| line > 0) else {
            return;
        };
        let index = line as usize - 1;
        // A line number means the source, not the formatted page.
        self.set_preview(false);
        self.highlighted_line = Some(index);
        if matches!(self.content, Content::Text(_)) {
            self.scroll_to_row(self.row_for_line(index), 0, ScrollStrategy::Center);
        } else {
            self.pending_scroll = Some(index);
        }
        cx.notify();
    }

    // ---- find -----------------------------------------------------------------

    /// Opens the find bar, or returns to it if it is already open.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.content, Content::Page) {
            return;
        }
        // A Markdown file's formatted page is searched as it reads. Other
        // files drawn as they look are searched in their source.
        if !(self.is_markdown && self.preview) {
            self.set_preview(false);
        }
        self.find_open = true;
        let seed = self.find_seed();
        let editable = self.editable();
        self.find_bar.update(cx, |bar, cx| {
            bar.set_can_replace(editable, cx);
            // What is selected is what to look for, as in VS Code.
            if let Some(seed) = &seed {
                bar.set_query(seed, cx);
            }
            bar.focus(window, cx);
        });
        self.refresh_find(true, cx);
    }

    /// Opens the find bar with its row for replacing (`⌥⌘F`).
    fn open_replace(&mut self, _: &FindReplace, window: &mut Window, cx: &mut Context<Self>) {
        // Matches are replaced in the source, which a formatted page gives
        // way to when the file can be edited. What was selected on the page
        // is still what to look for.
        let seed = self.find_seed();
        if self.previewing() && self.buffer.is_some() {
            self.show_source(window, cx);
        }
        self.open_find(window, cx);
        if self.find_open {
            self.find_bar.update(cx, |bar, cx| {
                if let Some(seed) = &seed {
                    bar.set_query(seed, cx);
                }
                bar.focus_replace(window, cx)
            });
        }
    }

    fn on_find_event(&mut self, _: Entity<FindBar>, event: &FindEvent, cx: &mut Context<Self>) {
        match event {
            FindEvent::Changed => self.refresh_find(true, cx),
            FindEvent::Next => self.find_step(true, cx),
            FindEvent::Previous => self.find_step(false, cx),
            FindEvent::Replace => self.replace_match(cx),
            FindEvent::ReplaceAll => self.replace_all(cx),
            FindEvent::Dismissed => {
                self.find_open = false;
                self.find_matches.clear();
                self.page_matches.clear();
                self.find_current = None;
                self.page_reveal.cancel();
                cx.notify();
            }
        }
    }

    /// Searches the file again: its formatted page when that is showing,
    /// or else its source. `jump` moves to the first match at or below the
    /// top of the view; without it the view stays where it is.
    fn refresh_find(&mut self, jump: bool, cx: &mut Context<Self>) {
        let in_page = self.previewing();
        // Switched between the page and the source: the match that was
        // current is not one of these.
        let moved = in_page != self.find_in_page;
        self.find_in_page = in_page;
        let editable = self.editable();
        self.find_bar
            .update(cx, |bar, cx| bar.set_can_replace(editable, cx));
        if in_page {
            self.find_matches.clear();
            self.refresh_page_find(jump, moved, cx);
            return;
        }
        self.page_matches.clear();
        self.page_reveal.cancel();
        let matcher = self.find_bar.read(cx).matcher(cx);
        let mut matches = Vec::new();
        if let (true, Content::Text(text), Some(matcher)) =
            (self.find_open, &self.content, &matcher)
        {
            'lines: for (index, line) in text.lines.iter().enumerate() {
                for range in matcher.find_in(line) {
                    matches.push((index, range));
                    if matches.len() >= find::MAX_MATCHES {
                        break 'lines;
                    }
                }
            }
        }
        self.find_matches = matches;
        self.find_current = if self.find_matches.is_empty() {
            None
        } else if jump || moved {
            let top = self.top_source_row();
            let below = self
                .find_matches
                .iter()
                .position(|(line, _)| self.row_for_line(*line) >= top);
            Some(below.unwrap_or(0))
        } else {
            self.find_current
                .map(|current| current.min(self.find_matches.len() - 1))
        };
        if jump {
            self.reveal_current_match();
        }
        self.report_find(cx);
    }

    /// Steps to the match below (`forward`) or above the current one.
    pub fn find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.find_open {
            return;
        }
        self.sync_find(cx);
        self.find_current = find::step(self.find_current, self.find_total(), forward);
        if self.find_in_page {
            self.page_reveal.start();
        } else {
            self.reveal_current_match();
        }
        self.report_find(cx);
    }

    /// How many matches were found, where they were looked for.
    fn find_total(&self) -> usize {
        if self.find_in_page {
            self.page_matches.len()
        } else {
            self.find_matches.len()
        }
    }

    /// Searches again if what was searched has changed under the matches:
    /// the page gave way to the source or the other way round, or a
    /// diagram on the page has been drawn where its code was.
    fn sync_find(&mut self, cx: &mut Context<Self>) {
        if !self.find_open {
            return;
        }
        let in_page = self.previewing();
        if in_page != self.find_in_page || (in_page && diagrams::answers() != self.find_answers) {
            self.refresh_find(false, cx);
        }
    }

    /// [`FileView::refresh_find`] on the formatted page. `moved` says the
    /// source was searched before.
    fn refresh_page_find(&mut self, jump: bool, moved: bool, cx: &mut Context<Self>) {
        let matcher = self.find_bar.read(cx).matcher(cx);
        let folder = self.path.parent().unwrap_or(Path::new(""));
        self.find_answers = diagrams::answers();
        self.page_matches = match (&self.markdown, &matcher) {
            (Some(document), Some(matcher)) if self.find_open => document.find(matcher, folder),
            _ => Vec::new(),
        };
        let current = self.find_current.filter(|_| !moved);
        self.find_current = if self.page_matches.is_empty() {
            None
        } else if jump || current.is_none() {
            Some(self.first_match_on_page())
        } else {
            current.map(|current| current.min(self.page_matches.len() - 1))
        };
        if jump {
            self.page_reveal.start();
        }
        self.report_find(cx);
    }

    /// The first match at or below the top of the page as it is scrolled,
    /// or else the first of all.
    fn first_match_on_page(&self) -> usize {
        let top = self.page.logical_scroll_top();
        let view_top = self.page.viewport_bounds().top();
        self.page_matches
            .iter()
            .position(|found| {
                found.start.row > top.item_ix
                    || (found.start.row == top.item_ix
                        && self
                            .selection
                            .drawn_at(found.start)
                            .is_none_or(|at| at.origin.y >= view_top))
            })
            .unwrap_or(0)
    }

    /// Replaces the match the find bar is on, then moves on to the next
    /// one after what took its place.
    fn replace_match(&mut self, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        let Some(matcher) = self.find_bar.read(cx).matcher(cx) else {
            return;
        };
        let with = self.find_bar.read(cx).replacement(cx);
        let Some((line, shown)) = self
            .find_current
            .and_then(|current| self.find_matches.get(current))
            .cloned()
        else {
            self.find_step(true, cx);
            return;
        };
        let Some(buffer) = self.buffer.as_mut() else {
            return;
        };
        if line >= buffer.line_count() {
            return;
        }
        let text = buffer.line(line);
        let range = editor::from_shown(text, shown.start)..editor::from_shown(text, shown.end);
        // The match is still there as found, or it is not replaced.
        if !matcher.find_in(text).contains(&range) {
            self.refresh_find(true, cx);
            return;
        }
        let start = buffer.line_start(line);
        let replacement = matcher.replacement(&text[range.clone()], &with);
        let edited = buffer.replace(start + range.start..start + range.end, &replacement);
        // Go on from the end of what was put in, so a replacement that
        // matches is not replaced again.
        let after = buffer.head();
        let after_line = buffer.line_of(after);
        let after_shown = editor::to_shown(buffer.line(after_line), after - buffer.line_start(after_line));
        self.edited(edited, cx);
        let next = self
            .find_matches
            .iter()
            .position(|(line, range)| (*line, range.start) >= (after_line, after_shown));
        self.find_current = match next {
            Some(next) => Some(next),
            None if self.find_matches.is_empty() => None,
            None => Some(0),
        };
        self.reveal_current_match();
        self.report_find(cx);
    }

    /// Replaces every match of the find bar's query, as one step.
    fn replace_all(&mut self, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        let Some(matcher) = self.find_bar.read(cx).matcher(cx) else {
            return;
        };
        let with = self.find_bar.read(cx).replacement(cx);
        let Some(buffer) = self.buffer.as_mut() else {
            return;
        };
        let text = buffer.text();
        let mut out = String::with_capacity(text.len());
        let mut changed = false;
        for piece in text.split_inclusive('\n') {
            let line = piece.strip_suffix('\n').unwrap_or(piece);
            let line = line.strip_suffix('\r').unwrap_or(line);
            let mut at = 0;
            for range in matcher.find_in(line) {
                out.push_str(&line[at..range.start]);
                out.push_str(&matcher.replacement(&line[range.clone()], &with));
                at = range.end;
                changed = true;
            }
            out.push_str(&piece[at..]);
        }
        if !changed {
            return;
        }
        if let Some(edited) = buffer.rewrite(&out) {
            self.edited(edited, cx);
        }
    }

    fn report_find(&mut self, cx: &mut Context<Self>) {
        let (current, total) = (self.find_current, self.find_total());
        self.find_bar
            .update(cx, |bar, cx| bar.set_results(current, total, cx));
        cx.notify();
    }

    /// Scrolls so the current match is on screen, both down and across.
    fn reveal_current_match(&mut self) {
        let Some((line, range)) = self
            .find_current
            .and_then(|current| self.find_matches.get(current))
            .cloned()
        else {
            return;
        };
        let Content::Text(text) = &self.content else {
            return;
        };
        let handle = self.scroll.0.borrow().base_handle.clone();
        let viewport = handle.bounds().size;
        let offset = handle.offset();

        let row = self.row_for_line(line);
        let part = self.wraps.as_ref().map_or(0, |wraps| wraps.part_at(row, range.start));
        let screen = self.screen_row(row, part);
        let top = self.top_row();
        let visible_rows = (f32::from(viewport.height) / self.line_height()).floor() as usize;
        if screen < top || screen + 1 >= top + visible_rows.max(1) {
            self.row_scroll = Some((row, range.start, ScrollStrategy::Center));
        }
        // A line that wraps is all in view across.
        if self.wrap {
            return;
        }

        // The font is monospaced, so columns are a matter of counting.
        let Some(line_text) = text.lines.get(line) else {
            return;
        };
        let columns_before = line_text[..range.start.min(line_text.len())]
            .chars()
            .count();
        let columns = line_text[range.start.min(line_text.len())..range.end.min(line_text.len())]
            .chars()
            .count();
        let start = self.gutter_width + self.char_width * columns_before as f32;
        let end = start + self.char_width * columns as f32;
        let left = -offset.x;
        let right = left + viewport.width;
        if viewport.width > px(0.) && (end > right - px(24.) || start < left + self.gutter_width) {
            let target = (start - viewport.width / 2.).max(px(0.));
            handle.set_offset(point(-target, offset.y));
        }
    }

    /// The matches on one line: the index of the first, and their ranges.
    fn matches_on_line(&self, line: usize) -> (usize, &[(usize, Range<usize>)]) {
        let start = self.find_matches.partition_point(|(at, _)| *at < line);
        let end = self.find_matches.partition_point(|(at, _)| *at <= line);
        (start, &self.find_matches[start..end])
    }

    /// Switches between the unified diff and the plain file, keeping the
    /// same part of the file on screen.
    fn toggle_diff(&mut self, cx: &mut Context<Self>) {
        let Content::Text(text) = &self.content else {
            return;
        };
        let Some(changes) = &text.changes else {
            return;
        };
        let top = self.top_source_row();
        let new_top = if self.show_diff {
            changes.diff.line_of_row(top)
        } else {
            let line = top.min(text.lines.len().saturating_sub(1));
            changes.diff.row_of_line[line] as usize
        };
        self.show_diff = !self.show_diff;
        self.wraps_stale = true;
        // The rows it was made on are not the rows showing now.
        self.selection.clear();
        self.scroll_to_row(new_top, 0, ScrollStrategy::Top);
        cx.notify();
    }

    /// Scrolls to the next (`+1`) or previous (`-1`) run of changes.
    fn step_change(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Content::Text(text) = &self.content else {
            return;
        };
        let Some(changes) = &text.changes else {
            return;
        };
        let count = changes.diff.hunks.len() as isize;
        if count == 0 {
            return;
        }
        let next = match self.hunk_cursor {
            Some(current) => (current as isize + delta).rem_euclid(count),
            None if delta < 0 => count - 1,
            None => 0,
        } as usize;
        let row = changes.diff.hunks[next] as usize;
        let target = if self.show_diff {
            row
        } else {
            changes.diff.line_of_row(row)
        };
        self.hunk_cursor = Some(next);
        self.scroll_to_row(target, 0, ScrollStrategy::Center);
        cx.notify();
    }

    // ---- looking over a chat's changes -----------------------------------------

    /// Looks over what `chat` changed in this file, as Cursor shows an
    /// agent's work: the file is compared with how it was before the chat,
    /// and a bar steps through the changes and on to the chat's other
    /// files. `start` picks a change to go to; `own_tab` lets going on to
    /// another file take this tab.
    pub fn review(
        &mut self,
        chat: WeakEntity<AgentView>,
        start: Option<ReviewStart>,
        own_tab: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(entity) = chat.upgrade() else {
            return;
        };
        let (files, edits, seen) = {
            let chat = entity.read(cx);
            (chat.changed_paths(), chat.edits_to(&self.path), chat.edit_count())
        };
        // Each further change the chat makes, to this file or another, is
        // taken in, and the file compared again.
        let watch = cx.observe(&entity, |this, chat, cx| {
            let count = chat.read(cx).edit_count();
            if this.review.as_ref().is_none_or(|review| review.seen == count) {
                return;
            }
            let (files, edits) = {
                let chat = chat.read(cx);
                (chat.changed_paths(), chat.edits_to(&this.path))
            };
            if let Some(review) = &mut this.review {
                review.seen = count;
                review.files = files;
                review.edits = edits;
            }
            this.reload(cx);
        });
        let own_tab = own_tab
            || self.review.as_ref().is_some_and(|review| {
                review.own_tab && review.chat.entity_id() == chat.entity_id()
            });
        self.review = Some(Review {
            chat,
            files,
            edits,
            seen,
            own_tab,
            start,
            _watch: watch,
        });
        // The changes are marked in the source, not the formatted page.
        self.set_preview(false);
        self.show_diff = true;
        self.wraps_stale = true;
        self.reload(cx);
    }

    /// The chat whose changes to this file are being looked over.
    pub fn review_chat(&self) -> Option<WeakEntity<AgentView>> {
        self.review.as_ref().map(|review| review.chat.clone())
    }

    /// Whether this tab was opened to look over a chat's changes.
    pub fn reviews_in_own_tab(&self) -> bool {
        self.review.as_ref().is_some_and(|review| review.own_tab)
    }

    /// The file the chat changed after this one, or before it, going round
    /// from the last to the first.
    fn neighbor(&self, forward: bool) -> Option<PathBuf> {
        let files = &self.review.as_ref()?.files;
        let count = files.len() as isize;
        if count == 0 {
            return None;
        }
        let next = match files.iter().position(|file| *file == self.path) {
            Some(at) => (at as isize + if forward { 1 } else { -1 }).rem_euclid(count),
            None if forward => 0,
            None => count - 1,
        };
        Some(files[next as usize].clone()).filter(|file| *file != self.path)
    }

    /// Goes to the next change, or the previous, and past the last one of
    /// this file on to the chat's next file, as Cursor does.
    fn review_change(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.set_preview(false);
        let count = match &self.content {
            Content::Text(text) => text.changes.as_ref().map_or(0, |changes| changes.diff.hunks.len()),
            _ => 0,
        };
        let past_end = count == 0
            || match self.hunk_cursor {
                Some(at) if forward => at + 1 >= count,
                Some(at) => at == 0,
                None => false,
            };
        if past_end {
            if let Some(path) = self.neighbor(forward) {
                cx.emit(FileViewEvent::ReviewStep {
                    path,
                    last: !forward,
                });
                return;
            }
        }
        self.step_change(if forward { 1 } else { -1 }, cx);
    }

    fn review_file(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some(path) = self.neighbor(forward) {
            cx.emit(FileViewEvent::ReviewStep { path, last: false });
        }
    }

    /// The bar at the foot of a file being looked over: the changes in it,
    /// and the chat's other files, each a step away.
    fn render_review_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let review = self.review.as_ref()?;
        let count = match &self.content {
            Content::Text(text) => text.changes.as_ref().map_or(0, |changes| changes.diff.hunks.len()),
            _ => 0,
        };
        let changes: SharedString = match (count, self.hunk_cursor) {
            (0, _) => "No changes".into(),
            (count, Some(at)) => format!("{} of {count}", at + 1).into(),
            (1, None) => "1 change".into(),
            (count, None) => format!("{count} changes").into(),
        };
        let files = review.files.len();
        let can_move = count > 0 || files > 1;
        let button = |id: &'static str, name: &'static str, enabled: bool| {
            div()
                .id(id)
                .size(px(24.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(style::BUTTON_RADIUS))
                .when(enabled, |button| {
                    button
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::bg_hover()))
                })
                .child(icon(
                    name,
                    px(13.),
                    if enabled { theme::text_muted() } else { theme::text_faint() },
                ))
        };
        let bar = div()
            .id("review-bar")
            .occlude()
            .relative()
            .h(px(34.))
            .px(px(5.))
            .flex()
            .items_center()
            .gap(px(2.))
            .rounded(px(style::COMPOSER_RADIUS))
            .border_1()
            .border_color(style::edge())
            .bg(style::surface())
            .font_family(theme::UI_FONT)
            .text_size(px(12.))
            .text_color(theme::text_muted())
            .child(style::brushed_all(style::COMPOSER_RADIUS - 1.))
            .child(
                button("review-previous-change", "chevron-up", can_move)
                    .on_click(cx.listener(|this, _, _, cx| this.review_change(false, cx))),
            )
            .child(
                button("review-next-change", "chevron-down", can_move)
                    .on_click(cx.listener(|this, _, _, cx| this.review_change(true, cx))),
            )
            .child(
                div()
                    .min_w(px(70.))
                    .px(px(6.))
                    .text_color(theme::text())
                    .child(changes),
            )
            .when(files > 1, |bar| {
                let place: SharedString = match review.files.iter().position(|file| *file == self.path) {
                    Some(at) => format!("{} of {files}", at + 1).into(),
                    None => format!("{files} files").into(),
                };
                bar.child(div().w(px(1.)).h(px(16.)).mx(px(4.)).bg(style::edge()))
                    .child(
                        button("review-previous-file", "chevron-left", true)
                            .on_click(cx.listener(|this, _, _, cx| this.review_file(false, cx))),
                    )
                    .child(
                        div()
                            .px(px(4.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(icon("file", px(12.), theme::text_faint()))
                            .child(
                                div()
                                    .max_w(px(220.))
                                    .truncate()
                                    .text_color(theme::text())
                                    .child(self.title()),
                            )
                            .child(div().text_color(theme::text_faint()).child(place)),
                    )
                    .child(
                        button("review-next-file", "chevron-right", true)
                            .on_click(cx.listener(|this, _, _, cx| this.review_file(true, cx))),
                    )
            });
        Some(
            div()
                .absolute()
                .bottom(px(16.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(bar)
                .into_any_element(),
        )
    }

    /// Reads the file as Markdown again, off the UI thread.
    fn read_markdown(&mut self, cx: &mut Context<Self>) {
        if !self.is_markdown {
            return;
        }
        let path = self.path.clone();
        // What is being edited is the newest there is of the file.
        let edited = self.buffer.as_ref().map(|buffer| buffer.text().to_string());
        self.page_stale = false;
        self._markdown = Some(cx.spawn(async move |this, cx| {
            let document = cx
                .background_spawn(async move {
                    let source = edited.unwrap_or_else(|| {
                        let bytes = fs::read(&path).unwrap_or_default();
                        String::from_utf8_lossy(&bytes).into_owned()
                    });
                    markdown::parse(&source, &highlight_code)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                // A file that changed while open keeps its place on screen.
                let top = this.page.logical_scroll_top();
                this.page.reset(document.blocks.len());
                this.page.scroll_to(top);
                this.markdown = Some(document);
                // Its rows and pieces may be other blocks now.
                this.page_reveal = MatchReveal::default();
                if let Some(line) = this.page_line.take() {
                    this.show_page_at(line);
                }
                if this.preview {
                    this.selection.clear();
                }
                // The page's matches are of the page as it reads now.
                if this.find_open && this.previewing() {
                    this.refresh_find(false, cx);
                }
                cx.notify();
            });
        }));
    }

    fn render_page_row(&self, index: usize) -> AnyElement {
        let Some(document) = &self.markdown else {
            return div().into_any_element();
        };
        let folder = self.path.parent().unwrap_or(Path::new(""));
        let found = Found {
            matches: &self.page_matches,
            current: self.find_current,
            scroll: self.page_reveal.scroll(),
        };
        markdown::render_block(document, index, folder, &self.selection, found, self.zoom)
    }

    /// Shows the formatted page or the source. A selection made in one
    /// means nothing in the other, nor does where its text was drawn.
    fn set_preview(&mut self, preview: bool) {
        if self.preview != preview {
            self.preview = preview;
            self.selection.clear();
            self.selection.begin_frame();
        }
    }

    /// Switches a Markdown file between the formatted page and its source.
    fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page_kind.is_some() {
            self.set_preview(!self.preview);
            if let Some(surface) = self.surface() {
                if self.preview {
                    surface.focus();
                } else {
                    surface.unfocus();
                }
            }
            cx.notify();
            return;
        }
        if self.preview {
            self.show_source(window, cx);
        } else {
            self.show_page(cx);
        }
    }

    /// The line of the file at the top of the source as it is scrolled.
    fn top_line(&self) -> usize {
        let top = self.top_source_row();
        match self.shown_changes() {
            Some(changes) => changes.diff.line_of_row(top),
            None => top,
        }
    }

    /// Shows the formatted page, at the part of the file the source showed.
    fn show_page(&mut self, cx: &mut Context<Self>) {
        if self.preview || !matches!(self.content, Content::Text(_)) {
            self.set_preview(true);
            cx.notify();
            return;
        }
        let line = self.top_line();
        self.set_preview(true);
        self.save(cx);
        if self.page_stale || self.markdown.is_none() {
            self.page_line = Some(line);
            self.read_markdown(cx);
        } else {
            self.show_page_at(line);
        }
        cx.notify();
    }

    /// How many lines the source has.
    fn line_count(&self) -> usize {
        match &self.content {
            Content::Text(text) => text.lines.len(),
            _ => 0,
        }
    }

    /// Scrolls the page to the block that holds `line` of the source, and
    /// as far through the block as the line is.
    fn show_page_at(&mut self, line: usize) {
        let Some(document) = &self.markdown else {
            return;
        };
        let block = document.block_at_line(line);
        let lines = document.lines_of_block(block, self.line_count());
        let through = line.saturating_sub(lines.start) as f32 / lines.len().max(1) as f32;
        self.page.scroll_to(ListOffset {
            item_ix: block,
            offset_in_item: px(0.),
        });
        // How tall the block is will be known once it has been drawn.
        self.page_place = Some((block, through.clamp(0., 1.), 3));
    }

    /// Finishes [`FileView::show_page_at`] when the block has been measured.
    fn place_page(&mut self, cx: &mut Context<Self>) {
        let Some((block, through, tries)) = self.page_place.take() else {
            return;
        };
        match self.page.bounds_for_item(block) {
            Some(bounds) => self.page.scroll_to(ListOffset {
                item_ix: block,
                offset_in_item: bounds.size.height * through,
            }),
            None if tries > 0 => {
                self.page_place = Some((block, through, tries - 1));
                cx.notify();
            }
            None => {}
        }
    }

    /// The line of the source that the top of the page shows.
    fn page_top_line(&self) -> Option<usize> {
        let document = self.markdown.as_ref().filter(|_| self.previewing())?;
        let top = self.page.logical_scroll_top();
        let lines = document.lines_of_block(top.item_ix, self.line_count());
        let through = match self.page.bounds_for_item(top.item_ix) {
            Some(bounds) if bounds.size.height > px(0.) => {
                (top.offset_in_item / bounds.size.height).clamp(0., 1.)
            }
            _ => 0.,
        };
        let line = lines.start + (lines.len() as f32 * through) as usize;
        Some(line.min(lines.end.saturating_sub(1).max(lines.start)))
    }

    /// Shows the source, at the part of the file the page showed, with a
    /// cursor in it when it can be edited.
    fn show_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let line = self.page_top_line();
        self.page_place = None;
        self.set_preview(false);
        if let Some(line) = line {
            self.scroll_to_row(self.row_for_line(line), 0, ScrollStrategy::Top);
        }
        if let Some(buffer) = self.buffer.as_mut() {
            if !self.cursor {
                let at = buffer.line_start(line.unwrap_or(0));
                buffer.select(at, at);
                self.cursor = true;
            }
            window.focus(&self.focus_handle);
        }
        cx.notify();
    }

    // ---- selection ------------------------------------------------------------

    /// Whether the formatted page, rather than the source, is showing.
    fn previewing(&self) -> bool {
        self.is_markdown && self.preview && matches!(self.content, Content::Text(_))
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if crate::platform::context_click(event) {
            if self.previewing() {
                let folder = self.path.parent().unwrap_or(Path::new(""));
                if let Some(link) = self.selection.link_at(event.position)
                    .and_then(|address| links::MenuLink::markdown(&address, folder, false))
                {
                    window.prevent_default();
                    cx.stop_propagation();
                    cx.emit(FileViewEvent::LinkMenu(event.position, link));
                }
            }
            return;
        }
        window.focus(&self.focus_handle);
        self.nav_note = None;
        // `⌘`-click goes where a path, a link or a name points.
        if event.modifiers.secondary() && event.click_count == 1 && !event.modifiers.shift {
            if let Some(pointed) = self.pointed_at(event.position) {
                self.go_to_pointed(pointed.target, cx);
                self.clear_pointed(cx);
                return;
            }
        }
        self.selection
            .press(event.position, event.click_count, event.modifiers.shift);
        if event.click_count >= 3 && !event.modifiers.shift {
            self.select_wrapped_line();
        }
        self.take_selection();
        cx.notify();
    }

    /// Carries the selection to where the mouse was dragged. `bounds` is
    /// the area the text is shown in.
    fn on_drag(&mut self, event: &MouseMoveEvent, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        if !self.selection.is_dragging() {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            // The button was let go where the window did not hear of it.
            self.selection.release(event.position);
            cx.notify();
            return;
        }
        // Dragging past the top or bottom scrolls on to more of the text.
        let y = event.position.y;
        let past = (y - bounds.bottom()).max(px(0.)) + (y - bounds.top()).min(px(0.));
        if past != px(0.) {
            if self.previewing() {
                self.page.scroll_by(past);
            } else {
                let handle = self.scroll.0.borrow().base_handle.clone();
                let offset = handle.offset();
                let top = (offset.y - past).clamp(-handle.max_offset().height, px(0.));
                handle.set_offset(point(offset.x, top));
            }
        }
        if self.selection.drag(event.position) || past != px(0.) {
            self.take_selection();
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if !self.selection.is_dragging() {
            return;
        }
        // Pressing and letting go of a link, without selecting, follows it.
        if let Some(address) = self.selection.release(event.position) {
            self.follow_link(&address, cx);
        }
        cx.notify();
    }

    // ---- ⌘-click and Go to Definition -------------------------------------------

    /// What the text under `position` points at: a path or URL, the file
    /// an import or `mod` line names, or else a name to look up.
    fn pointed_at(&self, position: Point<Pixels>) -> Option<Pointed> {
        if self.previewing() || self.showing_page() {
            return None;
        }
        let Content::Text(text) = &self.content else {
            return None;
        };
        let (place, _) = self.selection.hit(position)?;
        let place = self.unwrapped(place);
        let row = place.row;
        let shown = self.row_text(text, row)?;
        let offset = place.offset.min(shown.len());
        let line = match self.shown_changes() {
            Some(changes) => changes
                .diff
                .rows
                .get(row)
                .filter(|shown| shown.kind != RowKind::Removed)
                .map(|shown| shown.index as usize),
            None => Some(row),
        };
        let folder = self.path.parent().unwrap_or(&self.root).to_path_buf();
        let link = |range: Range<usize>, target: LinkTarget| Pointed {
            row,
            range,
            target: Goes::Link(target),
        };
        let file = |path: PathBuf| LinkTarget::File {
            file_url: None,
            is_dir: path.is_dir(),
            path,
            line: None,
            column: None,
        };

        let chars: Vec<char> = shown.chars().collect();
        let index = shown[..offset].chars().count();
        let bases = [folder.clone(), self.root.clone()];
        if let Some(found) = links::find_link_at(&chars, index, &bases, &links::fs_probe) {
            let byte = |char_index: usize| {
                shown
                    .char_indices()
                    .nth(char_index)
                    .map_or(shown.len(), |(at, _)| at)
            };
            return Some(link(byte(found.range.start)..byte(found.range.end), found.target));
        }
        if let Some((range, spec)) = definition::quoted_at(shown, offset) {
            if let Some(path) = definition::import_target(spec, &folder, &links::fs_probe) {
                return Some(link(range, file(path)));
            }
        }
        if let Some((range, path)) = definition::rust_module(shown, &self.path, &links::fs_probe) {
            if range.contains(&offset) {
                return Some(link(range, file(path)));
            }
        }
        let (range, name) = definition::name_at(shown, offset)?;
        Some(Pointed {
            row,
            target: Goes::Definition {
                name: name.to_string(),
                line: line?,
                at: range.start,
            },
            range,
        })
    }

    /// Underlines what the pointer is over while `⌘` is held.
    fn point_at(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let place = self.selection.hit(position).map(|(place, _)| place);
        if place.is_some() && place == self.pointed_place {
            return;
        }
        self.pointed_place = place;
        let pointed = place.and_then(|_| self.pointed_at(position));
        if pointed != self.pointed {
            self.pointed = pointed;
            cx.notify();
        }
    }

    fn clear_pointed(&mut self, cx: &mut Context<Self>) {
        self.pointed_place = None;
        if self.pointed.take().is_some() {
            cx.notify();
        }
    }

    /// Follows the pointer while it moves over the text, for `⌘`-hover.
    fn on_pointer_move(&mut self, event: &MouseMoveEvent, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        if event.modifiers.secondary()
            && event.pressed_button.is_none()
            && bounds.contains(&event.position)
        {
            self.point_at(event.position, cx);
        } else if self.pointed.is_some() || self.pointed_place.is_some() {
            self.clear_pointed(cx);
        }
    }

    fn on_modifiers_changed(
        &mut self,
        event: &gpui::ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.modifiers.secondary() {
            self.point_at(window.mouse_position(), cx);
        } else {
            self.clear_pointed(cx);
        }
    }

    fn go_to_pointed(&mut self, target: Goes, cx: &mut Context<Self>) {
        match target {
            Goes::Link(LinkTarget::Url(url)) => cx.open_url(&url),
            Goes::Link(LinkTarget::File { path, line, .. }) => {
                let path = links::normalize(&path);
                match line {
                    Some(line) if path == self.path => self.go_to_line(Some(line), cx),
                    Some(line) => cx.emit(FileViewEvent::OpenAt(path, line)),
                    None if path == self.path => {}
                    None => cx.emit(FileViewEvent::OpenPath(path)),
                }
            }
            Goes::Definition { name, line, at } => self.find_definition(name, line, at, cx),
        }
    }

    /// `F12`: goes to where the name at the cursor, or selected, is
    /// defined.
    fn go_to_definition(&mut self, _: &GoToDefinition, _: &mut Window, cx: &mut Context<Self>) {
        let Content::Text(text) = &self.content else {
            return;
        };
        let place = match (&self.buffer, self.editing()) {
            (Some(buffer), true) => self.place_of(buffer.head()),
            _ => self.selection.range().map(|range| range.start),
        };
        let Some(place) = place.map(|place| self.unwrapped(place)) else {
            return;
        };
        let line = match self.shown_changes() {
            Some(changes) => changes
                .diff
                .rows
                .get(place.row)
                .filter(|shown| shown.kind != RowKind::Removed)
                .map(|shown| shown.index as usize),
            None => Some(place.row),
        };
        let Some(shown) = self.row_text(text, place.row) else {
            return;
        };
        let (Some(line), Some((range, name))) = (line, definition::name_at(shown, place.offset))
        else {
            return;
        };
        let name = name.to_string();
        self.find_definition(name, line, range.start, cx);
    }

    /// Looks for where `name`, used at byte `at` of `line` (counted from 0)
    /// as drawn, is defined, and goes there: in this file, or in a tab of
    /// its own.
    fn find_definition(&mut self, name: String, line: usize, at: usize, cx: &mut Context<Self>) {
        let Content::Text(text) = &self.content else {
            return;
        };
        self.stop_definition.store(true, Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        self.stop_definition = stop.clone();
        let lines = text.lines.clone();
        let path = self.path.clone();
        let root = self.root.clone();
        self._definition = Some(cx.spawn(async move |this, cx| {
            let looked_for = name.clone();
            let found = cx
                .background_spawn(async move {
                    let text = lines.join("\n");
                    let here = definition::find(&name, &path, &text, (line, at), &[], &stop);
                    if here.is_some() || stop.load(Ordering::Relaxed) {
                        return here;
                    }
                    let files = if root.is_dir() {
                        file_search::list_files(&root)
                    } else {
                        Vec::new()
                    };
                    definition::find(&name, &path, &text, (line, at), &files, &stop)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match found {
                    Some(found) if found.path == this.path => {
                        this.go_to_line(Some(found.line as u32 + 1), cx);
                        this.select_on_line(found.line, found.range);
                    }
                    Some(found) => cx.emit(FileViewEvent::OpenAt(found.path, found.line as u32 + 1)),
                    None => {
                        this.nav_note = Some(format!("No definition found for {looked_for}").into());
                    }
                }
                cx.notify();
            });
        }));
    }

    /// The text selected, to mark wherever else it is: on one line, not
    /// blank, and not long. A word is only marked where it is whole.
    fn echo(&self) -> Option<find::Matcher> {
        let selected = self.selection.range()?;
        if self.unwrapped(selected.start).row != self.unwrapped(selected.end).row {
            return None;
        }
        let text = self.selected_text()?;
        if text.trim().is_empty() || text.chars().count() > 200 || text.contains('\n') {
            return None;
        }
        let options = find::FindOptions {
            match_case: true,
            whole_word: text.chars().all(find::is_word_char),
            regex: false,
        };
        find::Matcher::new(&text, options).ok().flatten()
    }

    /// Selects bytes `range` of `line` (counted from 0) as drawn.
    fn select_on_line(&mut self, line: usize, range: Range<usize>) {
        let row = self.row_for_line(line);
        let start = self.wrapped(Place {
            row,
            piece: 0,
            offset: range.start,
        });
        let end = self.wrapped(Place {
            row,
            piece: 0,
            offset: range.end,
        });
        self.selection.set(start..end, false);
        self.take_selection();
    }

    /// The text of a row of the source: a line of the file or, among its
    /// changes, one that was removed from it.
    fn row_text<'a>(&'a self, text: &'a TextContent, row: usize) -> Option<&'a SharedString> {
        let Some(changes) = self.shown_changes() else {
            return text.lines.get(row);
        };
        let shown = changes.diff.rows.get(row)?;
        match shown.kind {
            RowKind::Removed => changes.base.get(shown.index as usize),
            _ => text.lines.get(shown.index as usize),
        }
    }

    /// The text selected with the mouse, if any.
    fn selected_text(&self) -> Option<String> {
        if let (true, Some(buffer)) = (self.editing(), &self.buffer) {
            // The file's own text, tabs and all.
            return Some(buffer.text()[buffer.selection()].to_string());
        }
        let selected = self.selection.range()?;
        let Content::Text(text) = &self.content else {
            return None;
        };
        if self.previewing() {
            return Some(self.markdown.as_ref()?.text_between(&selected));
        }
        let selected = self.unwrapped(selected.start)..self.unwrapped(selected.end);
        let rows = match self.shown_changes() {
            Some(changes) => changes.diff.rows.len(),
            None => text.lines.len(),
        };
        let mut out = String::new();
        for row in selected.start.row..rows.min(selected.end.row.saturating_add(1)) {
            let Some(line) = self.row_text(text, row) else {
                break;
            };
            let Some(part) = selection::part(&selected, row, 0, line) else {
                continue;
            };
            out.push_str(&line[part.range]);
            if part.continues && row + 1 < rows {
                out.push('\n');
            }
        }
        Some(out)
    }

    /// What `⌘F` and `⌘⇧F` look for when they open, as in VS Code: the
    /// text selected, when it is on one line.
    pub fn find_seed(&self) -> Option<String> {
        self.selected_text()
            .filter(|text| !text.trim().is_empty() && !text.contains('\n'))
    }

    /// What ⌘L puts in a chat: the text selected and the lines of the file
    /// it is on, or with nothing selected, the file itself.
    pub fn quote(&self) -> Quote {
        let path = Some(self.path.clone());
        let Some(text) = self.selected_text().filter(|text| !text.trim().is_empty()) else {
            return Quote {
                path,
                lines: None,
                text: None,
            };
        };
        Quote {
            path,
            lines: self.selected_lines(),
            text: Some(text),
        }
    }

    /// The first and last lines of the file the selection is on, counting
    /// from 1. None on a formatted page, whose rows are not the file's.
    fn selected_lines(&self) -> Option<(u32, u32)> {
        let line_of = |text: &str, offset: usize| text[..offset].matches('\n').count() as u32 + 1;
        if let (true, Some(buffer)) = (self.editing(), &self.buffer) {
            let text = buffer.text();
            let selected = buffer.selection();
            // A selection running to the start of a line ends on the one
            // before it.
            let end = if selected.end > selected.start && text[..selected.end].ends_with('\n') {
                selected.end - 1
            } else {
                selected.end
            };
            return Some((line_of(text, selected.start), line_of(text, end)));
        }
        if self.previewing() {
            return None;
        }
        let selected = self.selection.range()?;
        let selected = self.unwrapped(selected.start)..self.unwrapped(selected.end);
        let Content::Text(text) = &self.content else {
            return None;
        };
        let changes = self.shown_changes();
        let rows = changes.map_or(text.lines.len(), |changes| changes.diff.rows.len());
        let mut lines = (selected.start.row..rows.min(selected.end.row.saturating_add(1)))
            .filter(|&row| {
                self.row_text(text, row)
                    .and_then(|line| selection::part(&selected, row, 0, line))
                    .is_some_and(|part| !part.range.is_empty() || part.continues)
            })
            // A line taken out among the changes is not in the file now.
            .filter_map(|row| match changes {
                None => Some(row as u32 + 1),
                Some(changes) => changes
                    .diff
                    .rows
                    .get(row)
                    .filter(|shown| shown.kind != RowKind::Removed)
                    .map(|shown| shown.index + 1),
            });
        let first = lines.next()?;
        Some((first, lines.last().unwrap_or(first)))
    }

    fn copy(&mut self, _: &terminal::Copy, _: &mut Window, cx: &mut Context<Self>) {
        if self.page_edit(EditCommand::Copy) {
            return;
        }
        if let Some(text) = self.selected_text().filter(|text| !text.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        if self.page_edit(EditCommand::SelectAll) {
            return;
        }
        if !matches!(self.content, Content::Text(_)) {
            return;
        }
        match self.buffer.as_mut().filter(|_| !self.preview) {
            Some(buffer) => {
                buffer.select_all();
                self.cursor = true;
            }
            None => self.selection.select_all(),
        }
        cx.notify();
    }

    // ---- editing --------------------------------------------------------------

    /// Whether the source is showing and can be edited.
    fn editable(&self) -> bool {
        self.buffer.is_some() && !self.preview && matches!(self.content, Content::Text(_))
    }

    /// Whether keys go to the text: it can be edited and has a cursor in it.
    fn editing(&self) -> bool {
        self.cursor && self.editable()
    }

    /// Where a byte of the file's text is drawn.
    fn place_of(&self, offset: usize) -> Option<Place> {
        let buffer = self.buffer.as_ref()?;
        let line = buffer.line_of(offset);
        Some(self.wrapped(Place {
            row: self.row_for_line(line),
            piece: 0,
            offset: editor::to_shown(buffer.line(line), offset - buffer.line_start(line)),
        }))
    }

    /// The byte of the file's text drawn at `place`. A place among lines
    /// that were removed from the file is the start of the next line in it.
    fn offset_at(&self, place: Place) -> Option<usize> {
        let buffer = self.buffer.as_ref()?;
        let place = self.unwrapped(place);
        let (line, shown) = match self.shown_changes() {
            Some(changes) => match changes.diff.rows.get(place.row) {
                Some(row) if row.kind != RowKind::Removed => (row.index as usize, place.offset),
                Some(_) => (changes.diff.line_of_row(place.row), 0),
                None => (usize::MAX, usize::MAX),
            },
            None => (place.row, place.offset),
        };
        if line >= buffer.line_count() {
            return Some(buffer.end());
        }
        Some(buffer.line_start(line) + editor::from_shown(buffer.line(line), shown))
    }

    /// Makes what the mouse selected the selection that keys work on.
    fn take_selection(&mut self) {
        if !self.editable() {
            return;
        }
        let Some((ends, reversed)) = self.selection.ends() else {
            return;
        };
        let (Some(start), Some(end)) = (self.offset_at(ends.start), self.offset_at(ends.end))
        else {
            return;
        };
        if let Some(buffer) = self.buffer.as_mut() {
            if reversed {
                buffer.select(end, start);
            } else {
                buffer.select(start, end);
            }
            self.cursor = true;
        }
    }

    /// Has the text drawn with the selection that keys work on, and with
    /// its cursor while the view has the keyboard.
    fn show_selection(&mut self, focused: bool) {
        if !self.editing() {
            return;
        }
        let Some(buffer) = self.buffer.as_ref() else {
            return;
        };
        let selected = buffer.selection();
        let (Some(start), Some(end), Some(head)) = (
            self.place_of(selected.start),
            self.place_of(selected.end),
            self.place_of(buffer.head()),
        ) else {
            return;
        };
        // A drag in progress knows better what it began with.
        if !self.selection.is_dragging() {
            self.selection.set(start..end, buffer.reversed());
        }
        self.selection.set_cursor(focused.then_some(head));
    }

    /// The row on screen the cursor is on, and how many columns along it.
    fn cursor_cell(&self) -> Option<(usize, usize)> {
        let buffer = self.buffer.as_ref()?;
        let Some(wraps) = &self.wraps else {
            let line = buffer.line_of(buffer.head());
            let column =
                editor::column_of(buffer.line(line), buffer.head() - buffer.line_start(line));
            return Some((self.row_for_line(line), column));
        };
        let place = self.place_of(buffer.head())?;
        let Content::Text(text) = &self.content else {
            return None;
        };
        let shown = self.row_text(text, place.row)?;
        let start = wraps.start(place.row, place.piece).min(shown.len());
        let before = shown.get(start..(start + place.offset).min(shown.len()))?;
        let column = wraps.indent(place.row, place.piece) + wrap::columns(before);
        Some((wraps.screen_row(place.row, place.piece), column))
    }

    /// How many rows of the source fit in the view.
    fn rows_in_view(&self) -> usize {
        let height = self.scroll.0.borrow().base_handle.bounds().size.height;
        ((f32::from(height) / self.line_height()).floor() as usize).max(1)
    }

    /// Scrolls no further than it takes to have the cursor on screen.
    fn scroll_to_cursor(&mut self) {
        let Some((row, column)) = self.cursor_cell() else {
            return;
        };
        let handle = self.scroll.0.borrow().base_handle.clone();
        let viewport = handle.bounds().size;
        if viewport.height <= px(0.) {
            return;
        }
        let offset = handle.offset();
        let top = gpui::px(row as f32 * self.line_height());
        let height = gpui::px(self.line_height());
        let mut y = -offset.y;
        if top < y {
            y = top;
        } else if top + height > y + viewport.height {
            y = top + height - viewport.height;
        }
        // The font is monospaced, so columns are a matter of counting.
        let across = self.gutter_width + self.char_width * column as f32;
        let margin = self.char_width * 4.;
        let mut x = -offset.x;
        if column == 0 || self.wraps.is_some() {
            x = px(0.);
        } else if across + margin > x + viewport.width {
            x = across + margin - viewport.width;
        } else if across - margin < x + self.gutter_width {
            x = (across - margin - self.gutter_width).max(px(0.));
        }
        handle.set_offset(point(-x.max(px(0.)), -y.max(px(0.))));
    }

    /// Where on screen the cursor is, for an input method to open beside.
    fn cursor_bounds(&self) -> Option<Bounds<Pixels>> {
        let (row, column) = self.cursor_cell()?;
        let handle = self.scroll.0.borrow().base_handle.clone();
        let (list, offset) = (handle.bounds(), handle.offset());
        Some(Bounds::new(
            point(
                list.left() + offset.x + self.gutter_width + self.char_width * column as f32,
                list.top() + offset.y + gpui::px(row as f32 * self.line_height()),
            ),
            size(px(1.5), gpui::px(self.line_height())),
        ))
    }

    /// Draws again the lines an edit touched, and sees that it is saved.
    fn edited(&mut self, edited: Edited, cx: &mut Context<Self>) {
        let (Some(buffer), Content::Text(text)) = (&self.buffer, &mut self.content) else {
            return;
        };
        let shown = |line: usize| SharedString::from(shown_line(buffer.line(line), usize::MAX));
        let lines = Arc::make_mut(&mut text.lines);
        let old = edited.first.min(lines.len())..(edited.first + edited.old).min(lines.len());
        // The colors of a line being typed in stay, near enough, until it
        // is colored again; without them it would flash at every key.
        let kept = (edited.old == 1 && edited.new == 1)
            .then(|| text.highlights.get(edited.first).cloned().flatten())
            .flatten();
        lines.splice(old.clone(), (edited.first..edited.first + edited.new).map(shown));
        text.highlights
            .splice(old, std::iter::repeat_n(None, edited.new));
        if lines.len() != buffer.line_count() {
            *lines = (0..buffer.line_count()).map(shown).collect();
            text.highlights = vec![None; lines.len()];
        } else if let (Some(kept), Some(line)) = (kept, lines.get(edited.first)) {
            text.highlights[edited.first] = Some(fit_spans(&kept, line));
        }
        text.longest = longest_of(lines);
        self.wraps_stale = true;
        text.changes = text
            .base
            .clone()
            .and_then(|base| changes_against(base, lines, text.longest));
        let lines = text.lines.clone();
        self.start_highlighting(lines, cx);
        self.text_changed(cx);
    }

    /// Draws the whole of the text being edited again, after something
    /// other than a key changed it.
    fn redraw_text(&mut self, cx: &mut Context<Self>) {
        let (Some(buffer), Content::Text(text)) = (&self.buffer, &mut self.content) else {
            return;
        };
        let Some((lines, longest)) = text_lines(buffer.text().as_bytes(), usize::MAX) else {
            return;
        };
        text.highlights = vec![None; lines.len()];
        text.lines = Arc::new(lines);
        text.longest = longest;
        self.wraps_stale = true;
        text.changes = text
            .base
            .clone()
            .and_then(|base| changes_against(base, &text.lines, longest));
        let lines = text.lines.clone();
        self.start_highlighting(lines, cx);
        self.highlighted_line = None;
        self.hunk_cursor = None;
        self.page_stale = true;
        if self.find_open {
            self.refresh_find(false, cx);
        }
        cx.notify();
    }

    /// What follows any edit: the marks that pointed at lines no longer
    /// do, and the file is written once the typing pauses.
    fn text_changed(&mut self, cx: &mut Context<Self>) {
        self.highlighted_line = None;
        self.hunk_cursor = None;
        self.page_stale = true;
        self.unsaved = true;
        self.save_note = None;
        self.reveal_cursor = true;
        if self.find_open {
            self.refresh_find(false, cx);
        }
        self.save_later(cx);
        cx.notify();
    }

    /// Writes the file once the typing has paused.
    fn save_later(&mut self, cx: &mut Context<Self>) {
        self._save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let _ = this.update(cx, |this, cx| this.save(cx));
        }));
    }

    /// The text an input method is composing: its line, and where in the
    /// line as drawn.
    fn composing(&self) -> Option<(usize, Range<usize>)> {
        let buffer = self.buffer.as_ref().filter(|_| self.editing())?;
        let marked = buffer.marked()?;
        let line = buffer.line_of(marked.start);
        let (start, text) = (buffer.line_start(line), buffer.line(line));
        let shown = |offset: usize| editor::to_shown(text, offset.saturating_sub(start).min(text.len()));
        Some((line, shown(marked.start)..shown(marked.end)))
    }

    /// Takes in the file's text as it now is on disk. What was typed and
    /// not yet written is kept wherever the two did not change the same
    /// words.
    fn absorb(&mut self, theirs: String) {
        match &mut self.buffer {
            Some(buffer) if self.unsaved && theirs != self.saved => {
                match editor::merge(&self.saved, buffer.text(), &theirs) {
                    Some(merged) => buffer.set_text(merged),
                    None => {
                        buffer.set_text(theirs.clone());
                        self.save_note = Some(EDIT_LOST.into());
                    }
                }
            }
            Some(buffer) if !self.unsaved && buffer.text() != theirs => {
                buffer.set_text(theirs.clone())
            }
            Some(_) => {}
            None => {
                let mut buffer = Buffer::new(theirs.clone());
                buffer.set_code(is_code(&self.path));
                self.buffer = Some(buffer);
            }
        }
        self.unsaved = self
            .buffer
            .as_ref()
            .is_some_and(|buffer| buffer.text() != theirs);
        self.saved = theirs;
    }

    /// Writes what was typed to the file. Returns whether the text being
    /// edited took in changes that something else had made to the file.
    fn flush(&mut self) -> bool {
        if !self.unsaved || self.buffer.is_none() {
            return false;
        }
        let mut absorbed = false;
        if file_stamp(&self.path) != self.stamp {
            // Something else wrote to the file since it was last read.
            match fs::read(&self.path).map(String::from_utf8) {
                Ok(Ok(theirs)) if theirs != self.saved => {
                    self.absorb(theirs);
                    absorbed = true;
                }
                Ok(Ok(_)) => {}
                // No longer text, or no longer there: not for typing over.
                Ok(Err(_)) => {
                    self.unsaved = false;
                    return false;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    self.unsaved = false;
                    return false;
                }
                Err(_) => {}
            }
        }
        let Some(buffer) = self.buffer.as_ref() else {
            return absorbed;
        };
        if self.unsaved {
            match fs::write(&self.path, buffer.text()) {
                Ok(()) => {
                    self.saved = buffer.text().to_string();
                    self.unsaved = false;
                    // Word of a dropped edit stays until the next one.
                    if self.save_note.as_ref().is_some_and(|note| note != EDIT_LOST) {
                        self.save_note = None;
                    }
                }
                Err(error) => {
                    self.save_note = Some(format!("Not saved: {error}").into());
                    return absorbed;
                }
            }
        }
        // The file as it now is holds nothing new to this view.
        self.stamp = file_stamp(&self.path);
        self.mtime = self.stamp.map(|(mtime, _)| mtime);
        absorbed
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.flush() {
            self.redraw_text(cx);
        }
        cx.notify();
    }

    fn save_now(&mut self, _: &Save, _: &mut Window, cx: &mut Context<Self>) {
        self.save(cx);
    }

    /// Whether a key pressed now is meant for the text: it is being
    /// edited, and the keyboard is in it rather than in the find bar.
    fn typing(&self, window: &Window) -> bool {
        self.editing() && self.focus_handle.is_focused(window)
    }

    fn paste(&mut self, _: &terminal::Paste, window: &mut Window, cx: &mut Context<Self>) {
        if self.page_edit(EditCommand::Paste) {
            return;
        }
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        let (true, Some(buffer), Some(text)) = (self.typing(window), self.buffer.as_mut(), text)
        else {
            return;
        };
        let edited = buffer.paste(&text.replace('\0', ""));
        self.edited(edited, cx);
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if self.page_edit(EditCommand::Cut) {
            return;
        }
        let (true, Some(buffer)) = (self.typing(window), self.buffer.as_mut()) else {
            return;
        };
        let selected = buffer.selection();
        if selected.is_empty() {
            // With nothing selected, the whole line, as in VS Code.
            let line = buffer.line(buffer.line_of(buffer.head())).to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(line + "\n"));
            let edited = buffer.delete_lines();
            self.edited(edited, cx);
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(
            buffer.text()[selected].to_string(),
        ));
        if let Some(edited) = buffer.erase(Reach::Character, false) {
            self.edited(edited, cx);
        }
    }

    /// Runs one of the line commands on the text being edited. Elsewhere
    /// the keys go on to whatever else has them.
    fn line_command(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        command: impl FnOnce(&mut Buffer) -> Option<Edited>,
    ) {
        let (true, Some(buffer)) = (self.typing(window), self.buffer.as_mut()) else {
            cx.propagate();
            return;
        };
        if let Some(edited) = command(buffer) {
            self.edited(edited, cx);
        }
    }

    fn move_line_up(&mut self, _: &MoveLineUp, window: &mut Window, cx: &mut Context<Self>) {
        self.line_command(window, cx, |buffer| buffer.move_lines(true));
    }

    fn move_line_down(&mut self, _: &MoveLineDown, window: &mut Window, cx: &mut Context<Self>) {
        self.line_command(window, cx, |buffer| buffer.move_lines(false));
    }

    fn copy_line_up(&mut self, _: &CopyLineUp, window: &mut Window, cx: &mut Context<Self>) {
        self.line_command(window, cx, |buffer| Some(buffer.copy_lines(true)));
    }

    fn copy_line_down(&mut self, _: &CopyLineDown, window: &mut Window, cx: &mut Context<Self>) {
        self.line_command(window, cx, |buffer| Some(buffer.copy_lines(false)));
    }

    fn delete_line(&mut self, _: &DeleteLine, window: &mut Window, cx: &mut Context<Self>) {
        self.line_command(window, cx, |buffer| Some(buffer.delete_lines()));
    }

    fn insert_line_below(&mut self, _: &InsertLineBelow, window: &mut Window, cx: &mut Context<Self>) {
        self.line_command(window, cx, |buffer| Some(buffer.insert_line(false)));
    }

    fn insert_line_above(&mut self, _: &InsertLineAbove, window: &mut Window, cx: &mut Context<Self>) {
        self.line_command(window, cx, |buffer| Some(buffer.insert_line(true)));
    }

    fn toggle_comment(&mut self, _: &ToggleComment, window: &mut Window, cx: &mut Context<Self>) {
        let marks = comment_marks(&self.path);
        self.line_command(window, cx, |buffer| {
            let (prefix, suffix) = marks?;
            buffer.toggle_comment(prefix, suffix)
        });
    }


    fn undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        if self.page_edit(EditCommand::Undo) {
            return;
        }
        // With no edit to undo, the window brings back a tab closed by
        // accident instead.
        let (true, Some(buffer)) = (self.typing(window), self.buffer.as_mut()) else {
            cx.propagate();
            return;
        };
        match buffer.undo() {
            Some(edited) => self.edited(edited, cx),
            None => cx.propagate(),
        }
    }

    fn redo(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        if self.page_edit(EditCommand::Redo) {
            return;
        }
        let (true, Some(buffer)) = (self.typing(window), self.buffer.as_mut()) else {
            return;
        };
        if let Some(edited) = buffer.redo() {
            self.edited(edited, cx);
        }
    }

    /// The keys that move the cursor and the ones that take text away.
    /// Keys that type go to the view as an input, below.
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.typing(window) {
            return;
        }
        let page = self.rows_in_view().saturating_sub(1).max(1) as isize;
        let Some(buffer) = self.buffer.as_mut() else {
            return;
        };
        // An input method that is composing gets the keys first.
        if buffer.marked().is_some() {
            return;
        }
        let held = event.keystroke.modifiers;
        let mac = cfg!(target_os = "macos");
        // The key that goes by words, and the one that goes all the way.
        let (word, far) = if mac {
            (held.alt, held.platform)
        } else {
            (held.control, false)
        };
        if (mac && held.control) || (!mac && (held.alt || held.platform)) {
            return;
        }
        let key = event.keystroke.key.as_str();
        let motion = match key {
            "left" if far => Some(Motion::LineStart),
            "left" if word => Some(Motion::WordLeft),
            "left" => Some(Motion::Left),
            "right" if far => Some(Motion::LineEnd),
            "right" if word => Some(Motion::WordRight),
            "right" => Some(Motion::Right),
            "up" if far => Some(Motion::Start),
            "up" => Some(Motion::Lines(-1)),
            "down" if far => Some(Motion::End),
            "down" => Some(Motion::Lines(1)),
            "home" if word && !mac => Some(Motion::Start),
            "home" => Some(Motion::LineStart),
            "end" if word && !mac => Some(Motion::End),
            "end" => Some(Motion::LineEnd),
            "pageup" => Some(Motion::Lines(-page)),
            "pagedown" => Some(Motion::Lines(page)),
            _ => None,
        };
        if let Some(motion) = motion {
            match motion {
                // Up and down go by the rows drawn, while lines wrap.
                Motion::Lines(rows) if self.wraps.is_some() => {
                    self.go_rows(rows, held.shift);
                }
                motion => buffer.go(motion, held.shift),
            }
            self.reveal_cursor = true;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let reach = if far {
            Reach::Line
        } else if word {
            Reach::Word
        } else {
            Reach::Character
        };
        let edited = match key {
            "backspace" if reach == Reach::Character => buffer
                .erase_pair()
                .or_else(|| buffer.erase(reach, false)),
            "backspace" => buffer.erase(reach, false),
            "delete" => buffer.erase(reach, true),
            "enter" if !far && !word => Some(buffer.newline()),
            "tab" if !far && !word => buffer.indent(held.shift),
            _ => return,
        };
        cx.stop_propagation();
        if let Some(edited) = edited {
            self.edited(edited, cx);
        }
    }

    /// Goes where a link in the formatted page points.
    fn follow_link(&mut self, address: &str, cx: &mut Context<Self>) {
        let folder = self.path.parent().unwrap_or(Path::new(""));
        match markdown::target(address, folder) {
            Target::Url(url) => cx.open_url(&url),
            Target::File(path) if path.exists() => cx.emit(FileViewEvent::OpenPath(path)),
            Target::File(_) | Target::Anchor => {}
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let opened = self.opened.clone();
        let edits = self.review.as_ref().map(|review| review.edits.clone());
        self._load = Some(cx.spawn(async move |this, cx| {
            let snapshot = cx
                .background_spawn(async move { snapshot(&path, opened, edits) })
                .await;
            let _ = this.update(cx, |this, cx| this.apply(snapshot, cx));
        }));
    }

    fn apply(&mut self, snapshot: Snapshot, cx: &mut Context<Self>) {
        self.mtime = snapshot.mtime;
        self.git_watch = snapshot.git_watch;
        self.git_stamp = snapshot.git_stamp;
        self.cancel_highlight.store(true, Ordering::Relaxed);
        self._highlight = None;
        // What was selected may not be there any more.
        self.selection.clear();
        self.wraps_stale = true;
        let mut editable = true;
        self.content = match snapshot.loaded {
            Loaded::Image => {
                editable = false;
                Content::Image
            }
            Loaded::Page => {
                editable = false;
                Content::Page
            }
            Loaded::Message(message) => {
                editable = false;
                Content::Message(message)
            }
            Loaded::Text {
                lines,
                longest,
                raw,
            } => {
                let lines = Arc::new(lines);
                if !snapshot.in_repository && self.opened.is_none() {
                    self.opened = Some(lines.clone());
                }
                match raw {
                    Some(theirs) => {
                        self.stamp = snapshot.mtime.map(|mtime| (mtime, theirs.len() as u64));
                        self.absorb(theirs);
                    }
                    None => editable = false,
                }
                self.start_highlighting(lines.clone(), cx);
                Content::Text(TextContent {
                    highlights: vec![None; lines.len()],
                    lines,
                    longest,
                    changes: snapshot.changes,
                    base: snapshot.base,
                    baseline_note: snapshot.baseline_note,
                })
            }
        };
        if !editable {
            self.buffer = None;
            self.unsaved = false;
            self.cursor = false;
        } else if self.unsaved {
            // What was typed since the file was last written is not in
            // the lines just read from it.
            self.redraw_text(cx);
            self.save_later(cx);
        }
        if matches!(self.content, Content::Text(_)) {
            self.read_markdown(cx);
        }
        // The set of changes may be different now, and so may the matches.
        self.hunk_cursor = None;
        if self.find_open {
            self.refresh_find(false, cx);
        }
        if matches!(self.content, Content::Text(_)) {
            if let Some(index) = self.pending_scroll.take() {
                self.scroll_to_row(self.row_for_line(index), 0, ScrollStrategy::Center);
            }
        }
        // A file opened to look over a chat's changes starts at one.
        if let Some(start) = self.review.as_mut().and_then(|review| review.start.take()) {
            self.step_change(if start == ReviewStart::Last { -1 } else { 1 }, cx);
        }
        cx.notify();
    }

    fn start_highlighting(&mut self, lines: Lines, cx: &mut Context<Self>) {
        self.cancel_highlight.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_highlight = cancel.clone();
        self.highlight_theme = theme::active_index();
        let path = self.path.clone();
        let (tx, mut rx) = unbounded::<(usize, Vec<LineHighlights>)>();
        let worker_lines = lines.clone();
        cx.background_spawn(async move {
            highlight_lines(&path, &worker_lines, &cancel, |start, chunk| {
                let _ = tx.unbounded_send((start, chunk));
            });
        })
        .detach();
        self._highlight = Some(cx.spawn(async move |this, cx| {
            while let Some((start, chunk)) = rx.next().await {
                let applied = this.update(cx, |this, cx| {
                    let Content::Text(text) = &mut this.content else {
                        return false;
                    };
                    // A reload replaced the text these spans were computed for.
                    if !Arc::ptr_eq(&text.lines, &lines) {
                        return false;
                    }
                    for (offset, spans) in chunk.into_iter().enumerate() {
                        if let Some(slot) = text.highlights.get_mut(start + offset) {
                            *slot = Some(spans);
                        }
                    }
                    cx.notify();
                    true
                });
                if !matches!(applied, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Reloads if the file changed on disk, or if a commit, checkout or
    /// reset moved the baseline it is compared against.
    pub fn check_for_changes(&mut self, cx: &mut Context<Self>) {
        self.check_page(cx);
        if self.checking || matches!(self.content, Content::Loading) {
            return;
        }
        self.checking = true;
        let path = self.path.clone();
        let git_watch = self.git_watch.clone();
        let known = (self.mtime, self.git_stamp);
        cx.spawn(async move |this, cx| {
            let current = cx
                .background_spawn(async move {
                    (file_mtime(&path), git_watch.as_deref().and_then(file_mtime))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.checking = false;
                if current != known {
                    this.reload(cx);
                }
            });
        })
        .detach();
    }

    pub fn copy_path(&self, cx: &mut App) {
        cx.write_to_clipboard(ClipboardItem::new_string(
            self.path.to_string_lossy().into_owned(),
        ));
    }

    // ---- pages ----------------------------------------------------------------

    /// Whether the file is being drawn as it looks, in a web view.
    fn showing_page(&self) -> bool {
        let Some(kind) = self.page_kind else {
            return false;
        };
        match &self.content {
            Content::Page => true,
            Content::Text(_) => self.preview || !kind.has_source(),
            _ => false,
        }
    }

    fn surface(&self) -> Option<&Surface> {
        self.web.as_ref()?.surface.as_ref()
    }

    /// Hands an Edit menu command to the page, when it is showing.
    fn page_edit(&self, command: EditCommand) -> bool {
        match self.surface().filter(|_| self.showing_page()) {
            Some(surface) => {
                surface.edit(command);
                true
            }
            None => false,
        }
    }

    /// Opens the web view the file is drawn in.
    fn open_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.page_kind else {
            return;
        };
        let site = Arc::new(Site::new(&self.path, &self.root, kind, PageColors::current()));
        let (events, mut received) = unbounded::<PageEvent>();
        let (surface, problem) = match Surface::new(window, site.clone(), events) {
            Ok(surface) => (Some(surface), None),
            Err(error) => (None, Some(format!("{error:#}").into())),
        };
        let listen = cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = received.next().await {
                let heard = this.update_in(cx, |this, window, cx| {
                    this.on_page_event(event, window, cx)
                });
                if heard.is_err() {
                    break;
                }
            }
        });
        // The page has the keyboard while the viewer does.
        let keyboard = [
            cx.on_focus(&self.focus_handle, window, |this, _, _| {
                if let Some(surface) = this.surface().filter(|_| this.showing_page()) {
                    surface.focus();
                }
            }),
            cx.on_blur(&self.focus_handle, window, |this, _, _| {
                if let Some(surface) = this.surface() {
                    surface.unfocus();
                }
            }),
        ];
        self.web = Some(WebPage {
            site,
            surface,
            problem,
            theme: theme::active_index(),
            checking: false,
            _events: listen,
            _keyboard: keyboard,
        });
    }

    fn on_page_event(&mut self, event: PageEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            PageEvent::Focus => window.focus(&self.focus_handle),
            PageEvent::Open(address) => {
                let file = self.web.as_ref().and_then(|web| web.site.file_at(&address));
                match file {
                    Some(path) if path.exists() => cx.emit(FileViewEvent::OpenPath(path)),
                    Some(_) => {}
                    None => {
                        let web = ["http://", "https://", "mailto:"];
                        if web.iter().any(|start| address.starts_with(start)) {
                            cx.open_url(&address);
                        }
                    }
                }
            }
            // The file's page has nothing else to say to Nexus.
            PageEvent::Message(_) => {}
        }
    }

    /// Draws the page again when a file it was made from has changed: the
    /// file itself, or a stylesheet, script or picture it uses.
    fn check_page(&mut self, cx: &mut Context<Self>) {
        let Some(web) = self.web.as_mut().filter(|web| web.surface.is_some()) else {
            return;
        };
        if web.checking {
            return;
        }
        let served = web.site.served();
        if served.is_empty() {
            return;
        }
        web.checking = true;
        cx.spawn(async move |this, cx| {
            let changed = cx
                .background_spawn(async move {
                    served.iter().any(|(path, written)| file_mtime(path) != *written)
                })
                .await;
            let _ = this.update(cx, |this, _| {
                let Some(web) = this.web.as_mut() else {
                    return;
                };
                web.checking = false;
                if changed {
                    web.site.forget_served();
                    if let Some(surface) = &web.surface {
                        surface.reload();
                    }
                }
            });
        })
        .detach();
    }

    /// The page, placed where the file's text would be.
    fn render_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.web.is_none() {
            self.open_page(window, cx);
        }
        let zoom = self.zoom * scale::get();
        let Some(web) = self.web.as_mut() else {
            return div().into_any_element();
        };
        // A page made here is made in the theme's colors.
        if web.theme != theme::active_index() {
            web.theme = theme::active_index();
            if web.site.themed() {
                web.site.set_colors(PageColors::current());
                if let Some(surface) = &web.surface {
                    surface.reload();
                }
            }
        }
        let Some(surface) = web.surface.clone() else {
            let problem = web.problem.clone().unwrap_or_default();
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::text_faint())
                .child(problem)
                .into_any_element();
        };
        surface.zoom(zoom);
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                // Only what is not cut off around it; the page cannot be.
                let shown = bounds.intersect(&window.content_mask().bounds);
                surface.place(shown);
            },
        )
        .size_full()
        .into_any_element()
    }

    fn render_lines(
        &self,
        range: Range<usize>,
        gutter_width: gpui::Pixels,
    ) -> Vec<impl IntoElement + use<>> {
        let Content::Text(text) = &self.content else {
            return Vec::new();
        };
        let shown = self.shown_changes();
        let composing = self.composing();
        let echo = self.echo();
        let echo_style = HighlightStyle {
            background_color: Some(
                Rgba {
                    a: 0.45,
                    ..theme::selection()
                }
                .into(),
            ),
            ..Default::default()
        };
        range
            .map(|screen| {
                // While lines wrap, a row on screen is part of a row of the source.
                let (row_index, part) = self.locate(screen);
                // Resolve the row to a kind, a line number and its text.
                let (kind, line_index, number, content) = match shown {
                    Some(changes) => {
                        let row = changes.diff.rows[row_index];
                        let index = row.index as usize;
                        match row.kind {
                            RowKind::Removed => {
                                (row.kind, None, index + 1, changes.base[index].clone())
                            }
                            kind => (kind, Some(index), index + 1, text.lines[index].clone()),
                        }
                    }
                    None => {
                        let added = text
                            .changes
                            .as_ref()
                            .is_some_and(|changes| changes.diff.line_added[row_index]);
                        let kind = if added { RowKind::Added } else { RowKind::Same };
                        (
                            kind,
                            Some(row_index),
                            row_index + 1,
                            text.lines[row_index].clone(),
                        )
                    }
                };

                let spans = line_index
                    .and_then(|index| text.highlights.get(index))
                    .and_then(|spans| spans.as_ref())
                    .filter(|spans| !spans.is_empty());
                let syntax: Vec<(Range<usize>, HighlightStyle)> = spans
                    .into_iter()
                    .flat_map(|spans| {
                        spans.iter().map(|(range, color)| {
                            (
                                range.clone(),
                                HighlightStyle {
                                    color: Some(*color),
                                    ..Default::default()
                                },
                            )
                        })
                    })
                    .collect();
                // The words of a changed line that differ from the line it
                // replaced stand out from the rest of it.
                let words = shown.and_then(|changes| changes.words.get(&row_index));
                let syntax = match words {
                    Some(words) => {
                        let tint = match kind {
                            RowKind::Removed => theme::red(),
                            _ => theme::green(),
                        };
                        let emphasis = HighlightStyle {
                            background_color: Some(Rgba { a: 0.24, ..tint }.into()),
                            ..Default::default()
                        };
                        let words = words
                            .iter()
                            .filter(|range| {
                                range.end <= content.len()
                                    && content.is_char_boundary(range.start)
                                    && content.is_char_boundary(range.end)
                            })
                            .map(|range| (range.clone(), emphasis));
                        combine_highlights(syntax, words).collect()
                    }
                    None => syntax,
                };
                // Wherever else the selected text is, as in VS Code.
                let syntax = match &echo {
                    Some(echo) => {
                        let found = echo.find_in(&content);
                        if found.is_empty() {
                            syntax
                        } else {
                            combine_highlights(syntax, found.into_iter().map(|range| (range, echo_style)))
                                .collect()
                        }
                    }
                    None => syntax,
                };
                let (first_match, found) = match line_index {
                    Some(index) if !self.find_matches.is_empty() => self.matches_on_line(index),
                    _ => (0, &[][..]),
                };
                let composed = composing
                    .as_ref()
                    .filter(|(line, _)| Some(*line) == line_index)
                    .map(|(_, range)| range.clone())
                    .filter(|range| {
                        range.end <= content.len()
                            && content.is_char_boundary(range.start)
                            && content.is_char_boundary(range.end)
                    });
                let styles: Vec<(Range<usize>, HighlightStyle)> = if let Some(range) = composed {
                    // What an input method is still composing is underlined.
                    let underline = HighlightStyle {
                        underline: Some(UnderlineStyle {
                            thickness: px(1.),
                            color: None,
                            wavy: false,
                        }),
                        ..Default::default()
                    };
                    combine_highlights(syntax, [(range, underline)]).collect()
                } else if found.is_empty() {
                    syntax
                } else {
                    let length = content.len();
                    let found = found.iter().enumerate().filter_map(|(offset, (_, range))| {
                        // A reload can leave a match pointing past a shorter line.
                        if range.end > length || !content.is_char_boundary(range.start) {
                            return None;
                        }
                        let style = if Some(first_match + offset) == self.find_current {
                            let (background, text) = find::current_match_colors();
                            HighlightStyle {
                                color: Some(text),
                                background_color: Some(background),
                                ..Default::default()
                            }
                        } else {
                            HighlightStyle {
                                background_color: Some(find::match_color()),
                                ..Default::default()
                            }
                        };
                        Some((range.clone(), style))
                    });
                    combine_highlights(syntax, found).collect()
                };
                // What `⌘` is held over is underlined, as a link is.
                let pointed = self
                    .pointed
                    .as_ref()
                    .filter(|pointed| pointed.row == row_index)
                    .map(|pointed| pointed.range.clone())
                    .filter(|range| {
                        range.end <= content.len()
                            && content.is_char_boundary(range.start)
                            && content.is_char_boundary(range.end)
                    });
                let styles: Vec<(Range<usize>, HighlightStyle)> = match &pointed {
                    Some(range) => {
                        let underline = HighlightStyle {
                            color: Some(theme::accent().into()),
                            underline: Some(UnderlineStyle {
                                thickness: px(1.),
                                color: Some(theme::accent().into()),
                                wavy: false,
                            }),
                            ..Default::default()
                        };
                        combine_highlights(styles, [(range.clone(), underline)]).collect()
                    }
                    None => styles,
                };
                // The part of the line this row shows, and its colors.
                let span = match &self.wraps {
                    Some(wraps) if wraps.parts(row_index) > 1 => {
                        wraps.range(row_index, part, content.len())
                    }
                    _ => 0..content.len(),
                };
                let pointed = pointed.and_then(|range| {
                    let start = range.start.max(span.start);
                    let end = range.end.min(span.end);
                    (start < end).then(|| start - span.start..end - span.start)
                });
                let (line, styles, indent) = match &self.wraps {
                    Some(wraps) if wraps.parts(row_index) > 1 => {
                        let span = wraps.range(row_index, part, content.len());
                        (
                            SharedString::from(content[span.clone()].to_string()),
                            wrap::clip(styles, &span),
                            wraps.indent(row_index, part),
                        )
                    }
                    _ => (content.clone(), styles, 0),
                };
                let styled = if styles.is_empty() {
                    StyledText::new(line.clone())
                } else {
                    StyledText::new(line.clone()).with_highlights(styles)
                };

                let highlighted = line_index.is_some() && line_index == self.highlighted_line;
                let unified = shown.is_some();
                let background = if highlighted {
                    Some(theme::line_highlight())
                } else if unified && kind == RowKind::Added {
                    Some(theme::diff_added_bg())
                } else if kind == RowKind::Removed {
                    Some(theme::diff_removed_bg())
                } else {
                    None
                };
                // A stripe beside the numbers marks a changed line, as in
                // Cursor; the stripes of a run of them join up.
                let stripe = |color: Rgba| {
                    div()
                        .w(px(3.))
                        .h(gpui::px(self.line_height()))
                        .bg(color)
                        .into_any_element()
                };
                let marker = match kind {
                    RowKind::Added => stripe(theme::green()),
                    RowKind::Removed => stripe(theme::red()),
                    RowKind::Same => div().into_any_element(),
                };
                // A line that is gone has no number in the file any more,
                // and the rest of a line that wraps shows only the first's.
                let number: SharedString = match kind {
                    RowKind::Removed => SharedString::default(),
                    _ if part > 0 => SharedString::default(),
                    _ => number.to_string().into(),
                };
                let number_color = if highlighted {
                    theme::text_muted()
                } else {
                    theme::text_faint()
                };

                div()
                    .h(gpui::px(self.line_height()))
                    // Fill the pane so row tints reach its right edge.
                    .w_full()
                    .flex()
                    .items_center()
                    .whitespace_nowrap()
                    .when_some(background, |row, color| row.bg(color))
                    .child(
                        div()
                            .w(gutter_width)
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_end()
                            .text_color(number_color)
                            .child(number)
                            .child(
                                div()
                                    .w(px(20.))
                                    .flex_none()
                                    .flex()
                                    .justify_center()
                                    .child(marker),
                            ),
                    )
                    .child(
                        div()
                            .pr(px(WRAP_MARGIN))
                            // The rest of a wrapped line lines up under its start.
                            .when(indent > 0, |line| line.pl(self.char_width * indent as f32))
                            .when(kind == RowKind::Removed, |line| {
                                line.text_color(theme::text_muted())
                            })
                            .child(
                                self.selection
                                    .text(row_index, part, line, styled)
                                    .links(pointed.map(|range| (range, Arc::from(""))).into_iter().collect()),
                            ),
                    )
            })
            .collect()
    }

    /// The change summary and controls shown beside the path.
    fn render_change_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let Content::Text(text) = &self.content else {
            return None;
        };
        let note = text.baseline_note;
        let Some(changes) = &text.changes else {
            // Nothing changed: just say what it was compared against, if
            // that is itself informative.
            return note
                .filter(|note| *note == "not committed yet")
                .map(|note| div().flex_none().child(note).into_any_element());
        };

        let small_button = |id: &'static str, name: &'static str| {
            div()
                .id(id)
                .size(px(20.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .cursor_pointer()
                .hover(|style| style.bg(theme::bg_active()))
                .child(icon(name, px(12.), theme::text_muted()))
        };
        Some(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.))
                .when(changes.diff.added > 0, |bar| {
                    bar.child(
                        div()
                            .text_color(theme::green())
                            .child(SharedString::from(format!("+{}", changes.diff.added))),
                    )
                })
                .when(changes.diff.removed > 0, |bar| {
                    bar.child(
                        div()
                            .text_color(theme::red())
                            .child(SharedString::from(format!("−{}", changes.diff.removed))),
                    )
                })
                .when_some(note, |bar, note| bar.child(note))
                .child(
                    small_button("previous-change", "chevron-up")
                        .on_click(cx.listener(|this, _, _, cx| this.step_change(-1, cx))),
                )
                .child(
                    small_button("next-change", "chevron-down")
                        .on_click(cx.listener(|this, _, _, cx| this.step_change(1, cx))),
                )
                .child(
                    div()
                        .id("toggle-diff")
                        .h(px(18.))
                        .px(px(7.))
                        .flex()
                        .items_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .map(|chip| {
                            if self.show_diff {
                                chip.bg(theme::bg_active()).text_color(theme::text())
                            } else {
                                chip.text_color(theme::text_muted())
                                    .hover(|style| style.bg(theme::bg_hover()))
                            }
                        })
                        .child("Diff")
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_diff(cx))),
                )
                .into_any_element(),
        )
    }
}

/// How many bytes into `text` a count of UTF-16 units is.
fn bytes_in(text: &str, utf16: usize) -> usize {
    let mut seen = 0;
    for (at, c) in text.char_indices() {
        if seen >= utf16 {
            return at;
        }
        seen += c.len_utf16();
    }
    text.len()
}

/// Typing, as the window delivers it: plain keys, and what an input method
/// composes.
impl EntityInputHandler for FileView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let buffer = self.buffer.as_ref()?;
        let range = buffer.from_utf16(range_utf16.start)..buffer.from_utf16(range_utf16.end);
        actual_range.replace(buffer.to_utf16(range.start)..buffer.to_utf16(range.end));
        Some(buffer.text()[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let buffer = self.buffer.as_ref().filter(|_| self.editing())?;
        let selected = buffer.selection();
        Some(UTF16Selection {
            range: buffer.to_utf16(selected.start)..buffer.to_utf16(selected.end),
            reversed: buffer.reversed(),
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let buffer = self.buffer.as_ref()?;
        let marked = buffer.marked()?;
        Some(buffer.to_utf16(marked.start)..buffer.to_utf16(marked.end))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        if let Some(buffer) = self.buffer.as_mut() {
            buffer.unmark();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (true, Some(buffer)) = (self.editing(), self.buffer.as_mut()) else {
            return;
        };
        let range =
            range_utf16.map(|range| buffer.from_utf16(range.start)..buffer.from_utf16(range.end));
        // Brackets and quotes typed in code come in pairs.
        if range.is_none() {
            match buffer.type_paired(text) {
                Some(Typed::Edited(edited)) => return self.edited(edited, cx),
                Some(Typed::Moved) => {
                    self.reveal_cursor = true;
                    return cx.notify();
                }
                None => {}
            }
        }
        let edited = buffer.insert(range, &text.replace('\0', ""));
        self.edited(edited, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        selected_utf16: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (true, Some(buffer)) = (self.editing(), self.buffer.as_mut()) else {
            return;
        };
        let range =
            range_utf16.map(|range| buffer.from_utf16(range.start)..buffer.from_utf16(range.end));
        let text = text.replace('\0', "");
        let selected =
            selected_utf16.map(|range| bytes_in(&text, range.start)..bytes_in(&text, range.end));
        let edited = buffer.compose(range, &text, selected);
        self.edited(edited, cx);
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.cursor_bounds()
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for FileView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pixels = window.scale_factor();
        // Before the first frame nothing has been placed by row height.
        let pixels_then = *self.pixels_per_point.get_or_insert(pixels);
        if self.scale != scale::get() || pixels_then != pixels {
            self.resize_text(|this| {
                this.scale = scale::get();
                this.pixels_per_point = Some(pixels);
            });
        }
        let text_system = window.text_system();
        let font_id = text_system.resolve_font(&gpui::font(theme::MONO_FONT));
        if let Ok(advance) = text_system.advance(font_id, theme::mono_text_size() * self.zoom, 'm') {
            self.char_width = advance.width;
        }
        // Syntax colors belong to the theme they were computed for.
        if self.highlight_theme != theme::active_index() {
            if let Content::Text(text) = &mut self.content {
                text.highlights = vec![None; text.lines.len()];
                let lines = text.lines.clone();
                self.start_highlighting(lines, cx);
                self.read_markdown(cx);
            } else {
                self.highlight_theme = theme::active_index();
            }
        }
        if let Content::Text(text) = &self.content {
            let last_number = match self.shown_changes() {
                Some(changes) => text.lines.len().max(changes.base.len()),
                None => text.lines.len(),
            };
            let digits = last_number.max(1).to_string().len().max(3);
            self.gutter_width = px(digits as f32 * 7.6 * self.zoom + 36.);
        }
        // Long lines break to the width the view was last drawn at.
        self.fit_rows();
        self.take_row_scroll();
        if std::mem::take(&mut self.reveal_cursor) && self.editing() {
            self.scroll_to_cursor();
        }
        self.sync_find(cx);
        let previewing = self.previewing();
        if previewing {
            // A page just switched to is put in place before a match on
            // it is brought into view.
            if self.page_place.is_some() {
                self.place_page(cx);
                self.page_reveal.retry(cx);
            } else {
                let target = self.find_current.and_then(|i| self.page_matches.get(i));
                self.page_reveal.take(
                    &self.page, &self.selection, target.map(|hit| (hit.start.row, hit)), cx,
                );
            }
        }
        // The text is about to say where it is drawn this time.
        self.selection.begin_frame();
        self.show_selection(self.focus_handle.is_focused(window));
        let page = previewing.then(|| match &self.markdown {
            Some(_) => list(
                self.page.clone(),
                cx.processor(|this, index: usize, _window, _cx| this.render_page_row(index)),
            )
            .size_full()
            .into_any_element(),
            // Still being read.
            None => div().into_any_element(),
        });
        let showing_page = self.showing_page();
        let web_page = showing_page.then(|| self.render_page(window, cx));
        let body = match &self.content {
            _ if page.is_some() => page.unwrap_or_else(|| div().into_any_element()),
            _ if web_page.is_some() => web_page.unwrap_or_else(|| div().into_any_element()),
            Content::Page => div().into_any_element(),
            Content::Loading => div().into_any_element(),
            Content::Message(message) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::text_faint())
                .child(message.clone())
                .into_any_element(),
            Content::Image => div()
                .size_full()
                .p_4()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    img(self.path.clone())
                        .max_w_full()
                        .max_h_full()
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element(),
            // Lines that wrap wait for the width they wrap at.
            Content::Text(_) if self.wrap && self.wraps.is_none() => div().into_any_element(),
            Content::Text(text) => {
                let (row_count, widest_row) = match self.shown_changes() {
                    Some(changes) => (changes.diff.rows.len(), changes.longest_row),
                    None => (text.lines.len(), text.longest),
                };
                let (row_count, sizing, widest_row) = match &self.wraps {
                    Some(wraps) => (
                        wraps.screen_rows(),
                        ListHorizontalSizingBehavior::FitList,
                        None,
                    ),
                    None => (
                        row_count,
                        ListHorizontalSizingBehavior::Unconstrained,
                        Some(widest_row),
                    ),
                };
                let gutter_width = self.gutter_width;
                uniform_list(
                    "file-lines",
                    row_count,
                    cx.processor(move |this, range: Range<usize>, _window, _cx| {
                        this.render_lines(range, gutter_width)
                    }),
                )
                .track_scroll(self.scroll.clone())
                // The last lines can be scrolled up clear of the review bar.
                .when(self.review.is_some(), |lines| lines.pb(px(64.)))
                .with_horizontal_sizing_behavior(sizing)
                .with_width_from_item(widest_row)
                .size_full()
                .into_any_element()
            }
        };
        let review_bar = self.render_review_bar(cx);
        // The change controls step through the source.
        let change_bar = if previewing || showing_page {
            None
        } else {
            self.render_change_bar(cx)
        };
        let chip = |id: &'static str, label: &'static str, on: bool| {
            div()
                .id(id)
                .flex_none()
                .h(px(18.))
                .px(px(7.))
                .flex()
                .items_center()
                .rounded(px(4.))
                .cursor_pointer()
                .map(|chip| {
                    if on {
                        chip.bg(theme::bg_active()).text_color(theme::text())
                    } else {
                        chip.text_color(theme::text_muted())
                            .hover(|style| style.bg(theme::bg_hover()))
                    }
                })
                .child(label)
        };
        // A Markdown file that can be edited is either being edited or
        // being read as a page.
        let edit_toggle = (self.is_markdown && self.buffer.is_some()).then(|| {
            chip("toggle-edit", "Edit", !self.preview)
                .on_click(cx.listener(|this, _, window, cx| this.show_source(window, cx)))
        });
        let wrap_toggle = (matches!(self.content, Content::Text(_)) && !previewing && !showing_page)
            .then(|| {
                chip("toggle-wrap", "Wrap", self.wrap).on_click(cx.listener(|this, _, _, cx| {
                    this.wrap = !this.wrap;
                    cx.notify();
                }))
            });
        let drawn = self.page_kind.is_some_and(|kind| kind.has_source());
        let preview_toggle = (self.is_markdown || drawn).then(|| {
            chip("toggle-preview", "Preview", self.preview)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_preview(window, cx)))
        });
        let save_note = self.save_note.clone().map(|note| {
            div()
                .flex_none()
                .text_color(theme::red())
                .child(note)
        });
        let nav_note = self.nav_note.clone().map(|note| {
            div()
                .flex_none()
                .text_color(theme::text_muted())
                .child(note)
        });
        // Keys that type reach the text through the window's input, which
        // is also how an input method composes into it.
        let typing = self
            .editing()
            .then(|| (self.focus_handle.clone(), cx.entity()));
        let find_bar = self.find_open.then(|| {
            div()
                .absolute()
                .top(px(8.))
                .left(px(8.))
                .right(px(18.))
                .flex()
                .justify_end()
                .child(self.find_bar.clone())
        });

        // Once a drag has begun it is followed wherever the pointer goes,
        // which an element only hears about while the pointer is over it.
        let view = cx.weak_entity();
        let body_width = self.body_width;
        let drag = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                // Lines that wrap are broken again for a new width.
                let width = bounds.size.width;
                if width != body_width {
                    let resized = view.clone();
                    window.on_next_frame(move |_, cx| {
                        let _ = resized.update(cx, |this, cx| {
                            if this.body_width != width {
                                this.body_width = width;
                                cx.notify();
                            }
                        });
                    });
                }
                if let Some((focus, entity)) = typing {
                    window.handle_input(&focus, ElementInputHandler::new(bounds, entity), cx);
                }
                let dragged = view.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        let _ = dragged.update(cx, |this, cx| {
                            this.on_drag(event, bounds, cx);
                            this.on_pointer_move(event, bounds, cx);
                        });
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                        let _ = view.update(cx, |this, cx| this.on_mouse_up(event, cx));
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg_app())
            .track_focus(&self.focus_handle)
            .key_context("FileView")
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::save_now))
            .on_action(cx.listener(Self::toggle_wrap))
            .on_action(cx.listener(Self::open_replace))
            .on_action(cx.listener(Self::move_line_up))
            .on_action(cx.listener(Self::move_line_down))
            .on_action(cx.listener(Self::copy_line_up))
            .on_action(cx.listener(Self::copy_line_down))
            .on_action(cx.listener(Self::delete_line))
            .on_action(cx.listener(Self::insert_line_below))
            .on_action(cx.listener(Self::insert_line_above))
            .on_action(cx.listener(Self::toggle_comment))
            .on_action(cx.listener(Self::go_to_definition))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .child(
                div()
                    .h(px(26.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px_3()
                    .border_b_1()
                    .border_color(theme::border())
                    .text_size(px(11.5))
                    .text_color(theme::text_faint())
                    .child(
                        div()
                            .id("file-path")
                            .min_w_0()
                            .truncate()
                            .cursor_pointer()
                            .hover(|style| style.text_color(theme::text_muted()))
                            .child(self.display_path.clone())
                            .on_click(cx.listener(|this, _, _, cx| this.copy_path(cx)))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(|_, event: &MouseDownEvent, _, cx| {
                                    cx.emit(FileViewEvent::PathMenu(event.position))
                                }),
                            ),
                    )
                    .child(div().flex_1())
                    .children(nav_note)
                    .children(save_note)
                    .children(change_bar)
                    .children(wrap_toggle)
                    .children(edit_toggle)
                    .children(preview_toggle),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .font_family(theme::MONO_FONT)
                    .text_size(theme::mono_text_size() * self.zoom)
                    .text_color(theme::text())
                    .relative()
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                    .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
                    .child(body)
                    .child(drag)
                    .children(find_bar)
                    .children(review_bar),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nexus-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn tabs_expand_to_stops_and_long_lines_truncate() {
        assert_eq!(prepare_line("\ta\tb"), "    a   b");
        let long = "x".repeat(MAX_LINE_CHARS + 50);
        assert_eq!(prepare_line(&long).chars().count(), MAX_LINE_CHARS + 1);
    }

    #[test]
    fn text_that_can_be_edited_loads_with_its_own_text() {
        let dir = temp_dir("editable");
        let raw_of = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            fs::write(&path, bytes).unwrap();
            match load(&path).0 {
                Loaded::Text { lines, raw, .. } => (lines, raw),
                _ => panic!("expected text"),
            }
        };
        let (lines, raw) = raw_of("notes.md", b"# Notes\r\n\tindented\n");
        assert_eq!(raw.as_deref(), Some("# Notes\r\n\tindented\n"));
        assert_eq!(lines, vec![SharedString::from("# Notes"), "    indented".into()]);
        // Any text can be edited, as in VS Code, but not text that is not
        // UTF-8, or has lines too long to draw whole.
        assert_eq!(raw_of("notes.txt", b"# Notes\n").1.as_deref(), Some("# Notes\n"));
        assert_eq!(raw_of("main.rs", b"fn main() {}\n").1.as_deref(), Some("fn main() {}\n"));
        assert_eq!(raw_of("latin.md", b"caf\xe9\n").1, None);
        let long = "x".repeat(MAX_EDIT_LINE + 1);
        assert_eq!(raw_of("long.md", long.as_bytes()).1, None);
        // A line being edited is drawn whole, and the editor agrees with
        // the view about where each character of it is.
        let (lines, raw) = raw_of("wide.md", "x".repeat(MAX_LINE_CHARS + 50).as_bytes());
        assert!(raw.is_some());
        assert_eq!(lines[0].len(), MAX_LINE_CHARS + 50);
        for line in ["", "plain", "\ta\tb", "a\u{1}b\u{85}c", "é\t😀\t\t!"] {
            let shown = shown_line(line, usize::MAX);
            assert_eq!(editor::to_shown(line, line.len()), shown.len(), "{line:?}");
            for (offset, _) in line.char_indices() {
                let at = editor::to_shown(line, offset);
                assert!(shown.is_char_boundary(at), "{line:?} at {offset}");
                assert_eq!(editor::from_shown(line, at), offset, "{line:?} at {offset}");
            }
        }

        let path = dir.join("locked.md");
        fs::write(&path, "# Locked\n").unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions.clone()).unwrap();
        assert!(matches!(load(&path).0, Loaded::Text { raw: None, .. }));
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(&path, permissions).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn each_language_comments_out_its_own_way() {
        let marks = |name: &str| comment_marks(Path::new(name));
        assert_eq!(marks("src/main.rs"), Some(("//", "")));
        assert_eq!(marks("app/page.tsx"), Some(("//", "")));
        assert_eq!(marks("scraper.py"), Some(("#", "")));
        assert_eq!(marks("Dockerfile"), Some(("#", "")));
        assert_eq!(marks(".env.local"), Some(("#", "")));
        assert_eq!(marks("schema.sql"), Some(("--", "")));
        assert_eq!(marks("index.html"), Some(("<!--", "-->")));
        assert_eq!(marks("site.css"), Some(("/*", "*/")));
        assert_eq!(marks("notes.unknown"), None);
        assert!(is_code(Path::new("src/main.rs")));
        assert!(!is_code(Path::new("README.md")));
        assert!(!is_code(Path::new("notes.txt")));
    }

    #[test]
    fn colors_fit_a_line_that_changed_under_them() {
        let red = Hsla::default();
        let spans = [(0..2, red), (2..6, red), (8..12, red)];
        assert_eq!(&*fit_spans(&spans, "abcd"), &[(0..2, red), (2..4, red)]);
        // Never through the middle of a character.
        let spans = [(0..1, red), (1..4, red), (3..9, red)];
        assert_eq!(&*fit_spans(&spans, "aéé"), &[(0..1, red), (3..5, red)]);
        let lines: Vec<SharedString> = vec!["ab".into(), "abcd".into(), "abcd".into()];
        assert_eq!(longest_of(&lines), 1);
        assert_eq!(longest_of(&[]), 0);
    }

    #[test]
    fn what_the_viewer_cannot_show_opens_elsewhere() {
        // Text, whatever it is called, and pictures open as a tab.
        assert_eq!(opening("rs", b"fn main() {}"), Opening::Here);
        assert_eq!(opening("pdf", b"plain text after all"), Opening::Here);
        assert_eq!(opening("", b""), Opening::Here);
        assert_eq!(opening("png", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"), Opening::Here);
        // A PDF is drawn as a page where there are pages.
        let pdf_opens = if web_view::SUPPORTED {
            Opening::Here
        } else {
            Opening::System
        };
        assert_eq!(opening("pdf", b"%PDF-1.7\n%\xe2\xe3\0\0"), pdf_opens);
        // Anything else with binary content goes to the system's program.
        assert_eq!(opening("zip", b"PK\x03\x04\x14\0\0\0"), Opening::System);
        assert_eq!(opening("", b"\0\x01\x02"), Opening::System);
        // A program is pointed at, never run.
        assert_eq!(opening("", b"\xcf\xfa\xed\xfe\x0c\0\0\x01"), Opening::Reveal);
        assert_eq!(opening("so", b"\x7fELF\x02\x01\x01\0"), Opening::Reveal);
        assert_eq!(opening("exe", b"MZ\x90\0\x03\0"), Opening::Reveal);
        assert_eq!(opening("msi", b"\xd0\xcf\x11\xe0\0\0"), Opening::Reveal);
        // The same container as an installer, but a document.
        assert_eq!(opening("doc", b"\xd0\xcf\x11\xe0\0\0"), Opening::System);

        let dir = temp_dir("opening");
        let pdf = dir.join("report.PDF");
        fs::write(&pdf, b"%PDF-1.7\n\0\0").unwrap();
        assert_eq!(opening_for(&pdf), pdf_opens);
        let notes = dir.join("notes.txt");
        fs::write(&notes, "hello").unwrap();
        assert_eq!(opening_for(&notes), Opening::Here);
        assert_eq!(opening_for(&dir.join("missing.bin")), Opening::Here);
        assert_eq!(opening_for(&dir), Opening::Here);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn loads_text_and_reports_binary() {
        let dir = temp_dir("load");
        let text_path = dir.join("a.txt");
        fs::write(&text_path, "one\r\ntwo longer\n").unwrap();
        match load(&text_path).0 {
            Loaded::Text {
                lines,
                longest,
                raw,
            } => {
                assert_eq!(lines, vec![SharedString::from("one"), "two longer".into()]);
                assert_eq!(longest, 1);
                assert_eq!(raw.as_deref(), Some("one\r\ntwo longer\n"));
            }
            _ => panic!("expected text"),
        }
        let binary_path = dir.join("b.bin");
        fs::write(&binary_path, [1u8, 0, 2]).unwrap();
        assert!(matches!(load(&binary_path).0, Loaded::Message(_)));
        assert!(matches!(load(&dir.join("missing")).0, Loaded::Message(_)));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn outside_git_changes_are_measured_from_when_the_file_was_opened() {
        let dir = temp_dir("opened");
        let path = dir.join("notes.txt");
        fs::write(&path, "one\ntwo\nthree\n").unwrap();

        // First load: nothing to compare against yet.
        let first = snapshot(&path, None, None);
        assert!(!first.in_repository);
        assert!(first.changes.is_none());
        let Loaded::Text { lines, .. } = first.loaded else {
            panic!("expected text")
        };
        let opened: Lines = Arc::new(lines);

        fs::write(&path, "one\n2\nthree\nfour\n").unwrap();
        let second = snapshot(&path, Some(opened), None);
        assert_eq!(second.baseline_note, Some("since opened"));
        let changes = second.changes.expect("file changed");
        assert_eq!((changes.diff.added, changes.diff.removed), (2, 1));
        assert_eq!(changes.base[1], SharedString::from("two"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_a_chat_changed_is_compared_with_how_it_was_before_the_chat() {
        use crate::agent::transcript::FileDiff;
        let dir = temp_dir("before-chat");
        let path = dir.join("app.py");
        fs::write(&path, "def greet(name):\n    return f\"Hello {name}\"\n").unwrap();
        let changed = |edits: FileEdits| snapshot(&path, None, Some(edits));

        // Claude Code said what the file held.
        let said = changed(FileEdits {
            original: Some("def greet(name):\n    return \"Hello \" + name\n".into()),
            diffs: vec![FileDiff::default()],
        });
        assert_eq!(said.baseline_note, Some("vs before this chat"));
        let changes = said.changes.expect("changed");
        assert_eq!((changes.diff.added, changes.diff.removed), (1, 1));
        // The changed words of the changed line are marked.
        assert_eq!(changes.words.len(), 2);

        // Codex's change is taken back out of the file.
        let taken_back = changed(FileEdits {
            original: None,
            diffs: vec![FileDiff::unified(
                "@@ -1,2 +1,2 @@\n def greet(name):\n-    return \"Hi\"\n+    return f\"Hello {name}\"\n",
            )],
        });
        let changes = taken_back.changes.expect("changed");
        assert_eq!(changes.base[1], SharedString::from("    return \"Hi\""));

        // A file the chat created is all new.
        let created = changed(FileEdits {
            original: Some("".into()),
            diffs: vec![FileDiff::created("x\n")],
        });
        let changes = created.changes.expect("changed");
        assert_eq!((changes.diff.added, changes.diff.removed), (2, 0));

        // A change that cannot be found in the file leaves the usual
        // comparison.
        let lost = changed(FileEdits {
            original: None,
            diffs: vec![FileDiff::unified("@@ -1 +1 @@\n-a\n+b\n")],
        });
        assert_ne!(lost.baseline_note, Some("vs before this chat"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_widest_row_can_be_a_removed_line() {
        let base: Lines = Arc::new(vec!["short".into(), "a much longer removed line".into()]);
        let lines: Vec<SharedString> = vec!["short".into(), "new".into()];
        let changes = changes_against(base, &lines, 0).unwrap();
        // Rows: same "short", removed long line, added "new".
        assert_eq!(changes.longest_row, 1);
        assert_eq!(changes.diff.rows.len(), 3);
    }

    #[test]
    fn custom_syntax_colors_reach_the_right_tokens() {
        use syntect::highlighting::Color;
        let colors = theme::SyntaxColors {
            comment: 0x010101,
            string: 0x020202,
            number: 0x030303,
            constant: 0x040404,
            keyword: 0x050505,
            function: 0x060606,
            type_name: 0x070707,
            tag: 0x080808,
            attribute: 0x090909,
            operator: 0x0a0a0a,
        };
        let custom = custom_syntax_theme(&colors, 0xeeeeee);
        assert_eq!(custom.scopes.len(), 10, "every selector parsed");

        let set = syntaxes();
        let syntax = set.find_syntax_by_extension("rs").unwrap();
        let mut highlighter = HighlightLines::new(syntax, &custom);
        let line = "fn main() { let s = \"hi\"; let n = 42; } // done\n";
        let regions = highlighter.highlight_line(line, set).unwrap();
        let color_of = |needle: &str| -> Color {
            regions
                .iter()
                .find(|(_, text)| text.contains(needle))
                .map(|(style, _)| style.foreground)
                .unwrap_or_else(|| panic!("no region for {needle:?}"))
        };
        let gray = |value: u8| Color {
            r: value,
            g: value,
            b: value,
            a: 0xff,
        };
        assert_eq!(color_of("fn"), gray(5));
        assert_eq!(color_of("main"), gray(6));
        assert_eq!(color_of("hi"), gray(2));
        assert_eq!(color_of("42"), gray(3));
        assert_eq!(color_of("done"), gray(1));
    }

    #[test]
    fn highlights_rust_source() {
        let lines: Vec<SharedString> =
            vec!["fn main() {".into(), "    let x = 1;".into(), "}".into()];
        let mut seen = Vec::new();
        highlight_lines(
            Path::new("main.rs"),
            &lines,
            &AtomicBool::new(false),
            |start, chunk| seen.push((start, chunk)),
        );
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].1.len(), 3);
        assert!(!seen[0].1[0].is_empty());
        for (line, spans) in lines.iter().zip(&seen[0].1) {
            for (range, _) in spans.iter() {
                assert!(range.end <= line.len() && line.is_char_boundary(range.end));
            }
        }
    }
}
