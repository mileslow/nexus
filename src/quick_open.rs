//! `⌘P`: go to a file by typing a few letters of its path, as in VS Code.
//! A box drops down over the top of the window and lists the folder's
//! files whose paths hold the letters typed, in order, best first; with
//! nothing typed it lists the files opened lately. `name:42` opens the file
//! at line 42, and `:42` goes to that line of the file showing.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, relative, uniform_list, App, Context, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, HighlightStyle, MouseButton, ScrollStrategy, SharedString, StyledText,
    Subscription, Task, UniformListScrollHandle, Window,
};

use crate::assets::icon;
use crate::file_search::{self, Indexed};
use crate::scale::px;
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme;

/// A list of the folder's files older than this is read again on opening.
const INDEX_LIFETIME: Duration = Duration::from_secs(10);
/// The most files a search lists.
const MAX_HITS: usize = 200;
/// How many files opened lately are remembered.
const MAX_RECENT: usize = 50;
/// The most rows shown before the list scrolls.
const VISIBLE_ROWS: usize = 12;
const ROW_HEIGHT: f32 = 28.;
const WIDTH: f32 = 600.;

pub enum QuickOpenEvent {
    /// Open this file, at a line (counted from 1) when one was typed.
    Open(PathBuf, Option<u32>),
    /// Closed from the list: focus goes back to the pane.
    Dismissed,
    /// Focus moved elsewhere, which closes the list and leaves focus there.
    Left,
}

/// A file the list offers.
struct Row {
    path: PathBuf,
    name: SharedString,
    /// The folder it is in, relative to the workspace's; empty at the top.
    folder: SharedString,
    /// Where the letters typed were found, as byte ranges of the name and
    /// of the folder.
    name_marks: Vec<Range<usize>>,
    folder_marks: Vec<Range<usize>>,
    /// Said faintly at the row's right end.
    note: Option<SharedString>,
}

pub struct QuickOpen {
    root: PathBuf,
    input: Entity<TextInput>,
    open: bool,
    /// Every file in the folder, as of `indexed_at`.
    files: Arc<Vec<Indexed>>,
    indexed_at: Option<Instant>,
    indexing: bool,
    /// Files opened in this window, the latest first.
    recent: Vec<PathBuf>,
    /// The file showing in the file viewer when the list was opened.
    current: Option<PathBuf>,
    rows: Vec<Row>,
    /// The line typed after the name, which every row opens at.
    line: Option<u32>,
    highlighted: usize,
    scroll: UniformListScrollHandle,
    /// Whether the files for what was typed are still being found.
    searching: bool,
    /// Return was pressed while they were: open the best file once found.
    open_when_found: bool,
    stop_search: Arc<AtomicBool>,
    _search: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<QuickOpenEvent> for QuickOpen {}

impl Focusable for QuickOpen {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl QuickOpen {
    pub fn new(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextInput::new("Search files by name (add :42 to go to a line)", cx)
        });
        let focus = input.focus_handle(cx);
        let subscriptions = vec![
            cx.subscribe(&input, |this, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Changed => this.search(cx),
                TextInputEvent::Submit => this.submit(cx),
                TextInputEvent::Cancel => this.dismiss(cx),
                TextInputEvent::MoveDown => this.move_highlight(1, cx),
                TextInputEvent::MoveUp => this.move_highlight(-1, cx),
            }),
            cx.on_focus_out(&focus, window, |this, _, window, cx| {
                // Another app being brought forward takes focus from every
                // window; the list is still there on coming back.
                if window.is_window_active() {
                    this.leave(cx);
                }
            }),
        ];
        Self {
            root,
            input,
            open: false,
            files: Arc::new(Vec::new()),
            indexed_at: None,
            indexing: false,
            recent: Vec::new(),
            current: None,
            rows: Vec::new(),
            line: None,
            highlighted: 0,
            scroll: UniformListScrollHandle::new(),
            searching: false,
            open_when_found: false,
            stop_search: Arc::new(AtomicBool::new(false)),
            _search: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Opens the list empty, with the files opened lately in it and the
    /// cursor in its box. `current` is the file showing, which comes first.
    pub fn show(&mut self, current: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.open = true;
        if let Some(current) = &current {
            self.note_opened(current.clone());
        }
        self.current = current;
        self.recent.retain(|path| path.is_file());
        self.input.update(cx, |input, cx| input.clear(cx));
        window.focus(&self.input.focus_handle(cx));
        // Agents add and remove files all the time.
        let stale = self
            .indexed_at
            .is_none_or(|at| at.elapsed() > INDEX_LIFETIME);
        if stale {
            self.reindex(cx);
        }
        self.search(cx);
    }

    /// Opens the list as [`Self::show`] does, with `text` typed in its box:
    /// `⌃G` opens it with `:`, to go to a line.
    pub fn show_typed(
        &mut self,
        current: Option<PathBuf>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show(current, window, cx);
        self.input.update(cx, |input, cx| input.set_text(text, cx));
    }

    /// Notes that `path` was opened, so the list offers it first.
    pub fn note_opened(&mut self, path: PathBuf) {
        self.recent.retain(|each| *each != path);
        self.recent.insert(0, path);
        self.recent.truncate(MAX_RECENT);
    }

    /// `⌘P` again while the list is open moves down it, as in VS Code.
    pub fn move_down(&mut self, cx: &mut Context<Self>) {
        self.move_highlight(1, cx);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        self.open_when_found = false;
        self.stop_searching();
        cx.notify();
    }

    fn stop_searching(&mut self) {
        self.stop_search.store(true, Ordering::Relaxed);
        self._search = None;
        self.searching = false;
    }

    /// Closes the list as focus goes elsewhere, or a press lands outside it.
    fn leave(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.close(cx);
            cx.emit(QuickOpenEvent::Left);
        }
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.close(cx);
            cx.emit(QuickOpenEvent::Dismissed);
        }
    }

    /// Lists the folder's files again, off the UI thread, then searches again.
    fn reindex(&mut self, cx: &mut Context<Self>) {
        if self.indexing {
            return;
        }
        self.indexing = true;
        let root = self.root.clone();
        cx.spawn(async move |this, cx| {
            let files = cx
                .background_spawn(async move { file_search::list_files(&root) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.indexing = false;
                this.indexed_at = Some(Instant::now());
                if *this.files != files {
                    this.files = Arc::new(files);
                    if this.open {
                        this.search(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Lists what the box's text finds: the files opened lately while it
    /// is empty, the file showing for a bare `:42`, and otherwise the files
    /// whose paths fit it, worked out off the UI thread.
    fn search(&mut self, cx: &mut Context<Self>) {
        self.stop_searching();
        let text = self.input.read(cx).text().to_string();
        let (name, line) = split_line(&text);
        self.line = line;
        if name.is_empty() {
            self.rows = match (&self.current, line) {
                (Some(current), Some(_)) => vec![self.row_for_path(current)],
                (None, Some(_)) => Vec::new(),
                (_, None) => {
                    let mut rows: Vec<Row> =
                        self.recent.iter().map(|path| self.row_for_path(path)).collect();
                    if let Some(first) = rows.first_mut() {
                        first.note = Some("recently opened".into());
                    }
                    rows
                }
            };
            // As in VS Code, Return with nothing typed goes back to the
            // file opened before the one showing.
            let showing_first = line.is_none()
                && self.current.is_some()
                && self.recent.first() == self.current.as_ref();
            let start = if showing_first && self.rows.len() > 1 { 1 } else { 0 };
            self.set_rows_highlighting(start, cx);
            if self.open_when_found {
                self.open_when_found = false;
                self.open_row(self.highlighted, cx);
            }
            return;
        }

        let stop = Arc::new(AtomicBool::new(false));
        self.stop_search = stop.clone();
        let files = self.files.clone();
        let root = self.root.clone();
        let recency: HashMap<PathBuf, usize> = self
            .recent
            .iter()
            .enumerate()
            .map(|(age, path)| (path.clone(), age))
            .collect();
        // Files opened lately that the listing leaves out (ignored by git,
        // or outside the folder) can still be found by name.
        let extras: Vec<Indexed> = self
            .recent
            .iter()
            .filter_map(|path| {
                let relative = relative_to(&self.root, path);
                let listed = files
                    .binary_search_by(|file| file.relative.as_str().cmp(&relative))
                    .is_ok();
                (!listed).then(|| Indexed::new(&root, &relative))
            })
            .collect();
        let query = name.to_string();
        self.searching = true;
        self._search = Some(cx.spawn(async move |this, cx| {
            let rows = cx
                .background_spawn(async move {
                    let lists: [&[Indexed]; 2] = [&extras, &files];
                    rank(&lists, &query, &recency, MAX_HITS, &stop)
                        .into_iter()
                        .map(|found| row_for(&lists[found.list][found.file], &found.at))
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.searching = false;
                this.rows = rows;
                this.set_rows_highlighting(0, cx);
                if this.open_when_found {
                    this.open_when_found = false;
                    this.open_row(this.highlighted, cx);
                }
            });
        }));
    }

    fn set_rows_highlighting(&mut self, row: usize, cx: &mut Context<Self>) {
        self.highlighted = row.min(self.rows.len().saturating_sub(1));
        self.scroll.scroll_to_item(self.highlighted, ScrollStrategy::Top);
        cx.notify();
    }

    fn row_for_path(&self, path: &Path) -> Row {
        let mut row = row_for(&Indexed::new(&self.root, &relative_to(&self.root, path)), &[]);
        row.path = path.to_path_buf();
        row
    }

    /// Moves the highlight `delta` rows along, going round at the ends.
    fn move_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let count = self.rows.len() as isize;
        let next = (self.highlighted as isize + delta).rem_euclid(count) as usize;
        let strategy = if next > self.highlighted {
            ScrollStrategy::Bottom
        } else {
            ScrollStrategy::Top
        };
        self.highlighted = next;
        self.scroll.scroll_to_item(next, strategy);
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.searching {
            // Still searching for what was just typed.
            self.open_when_found = true;
        } else {
            self.open_row(self.highlighted, cx);
        }
    }

    fn open_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        let path = row.path.clone();
        let line = self.line;
        self.close(cx);
        cx.emit(QuickOpenEvent::Open(path, line));
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let row = &self.rows[index];
        let highlighted = index == self.highlighted;
        let mark = HighlightStyle {
            color: Some(theme::accent().into()),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..HighlightStyle::default()
        };
        let marked = |text: &SharedString, marks: &[Range<usize>]| {
            StyledText::new(text.clone())
                .with_highlights(marks.iter().map(|range| (range.clone(), mark)))
        };
        let note = match self.line {
            Some(line) if highlighted => Some(SharedString::from(format!("line {line}"))),
            _ => row.note.clone(),
        };
        div()
            .id(("quick-open-row", index))
            .h(px(ROW_HEIGHT))
            .w_full()
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(5.))
            .cursor_pointer()
            .when(highlighted, |row| row.bg(theme::bg_active()))
            .hover(|style| style.bg(theme::bg_hover()))
            .child(icon("file", px(14.), theme::text_faint()))
            .child(
                div()
                    .flex_none()
                    .max_w(px(WIDTH * 0.6))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(marked(&row.name, &row.name_marks)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(11.5))
                    .text_color(theme::text_faint())
                    .child(marked(&row.folder, &row.folder_marks)),
            )
            .children(note.map(|note| {
                div()
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(theme::text_faint())
                    .child(note)
            }))
            .on_click(cx.listener(move |this, _, _, cx| this.open_row(index, cx)))
    }
}

impl Render for QuickOpen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return div().absolute().into_any_element();
        }
        // A short window shows fewer rows rather than running off its foot.
        let room = (f32::from(window.viewport_size().height) - f32::from(px(150.)))
            / f32::from(px(ROW_HEIGHT));
        let shown = self.rows.len().min(VISIBLE_ROWS.min(room.max(3.) as usize));
        let typed = !self.input.read(cx).text().trim().is_empty();
        let hint = if !self.rows.is_empty() {
            None
        } else if self.line.is_some() && split_line(self.input.read(cx).text()).0.is_empty() {
            Some("Open a file to go to a line in it")
        } else if !typed {
            Some("Type to find a file by name")
        } else if self.searching || (self.indexing && self.files.is_empty()) {
            Some("Searching\u{2026}")
        } else {
            Some("No file matches")
        };
        let body = match hint {
            Some(hint) => div()
                .h(px(ROW_HEIGHT))
                .px(px(10.))
                .flex()
                .items_center()
                .text_color(theme::text_faint())
                .child(hint)
                .into_any_element(),
            None => uniform_list(
                "quick-open-rows",
                self.rows.len(),
                cx.processor(|this, range: Range<usize>, _, cx| {
                    range
                        .map(|index| this.render_row(index, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.scroll.clone())
            .h(px(ROW_HEIGHT) * shown as f32)
            .into_any_element(),
        };

        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .pt(px(8.))
            .flex()
            .justify_center()
            .child(
                div()
                    .id("quick-open")
                    .occlude()
                    .w(px(WIDTH))
                    .max_w(relative(0.94))
                    .p(px(6.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .bg(theme::bg_sidebar())
                    .border_1()
                    .border_color(theme::border_strong())
                    .rounded(px(8.))
                    .shadow_lg()
                    .text_size(theme::ui_text_size())
                    .text_color(theme::text())
                    // A press in the list keeps the cursor in the box, so
                    // the list stays open until a row is picked.
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| this.leave(cx)))
                    .child(
                        div()
                            .h(px(30.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .rounded(px(6.))
                            .bg(theme::bg_input())
                            .border_1()
                            .border_color(theme::border())
                            .child(icon("search", px(13.), theme::text_faint()))
                            .child(self.input.clone()),
                    )
                    .child(body)
                    // A file drawn as a page would show through.
                    .child(crate::web_view::cover()),
            )
            .into_any_element()
    }
}

/// `path` as the list shows it: within `root` when it is inside it, and
/// whole otherwise.
fn relative_to(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative.to_string_lossy().replace('\\', "/")
}

/// A row for `file`, with the characters at `at` (counted in chars of its
/// relative path) marked.
fn row_for(file: &Indexed, at: &[usize]) -> Row {
    let name_start = file.relative.len() - file.name().len();
    let folder_len = file.folder().len();
    let mut name_marks = Vec::new();
    let mut folder_marks = Vec::new();
    for (index, (byte, letter)) in file.relative.char_indices().enumerate() {
        if at.binary_search(&index).is_err() {
            continue;
        }
        let end = byte + letter.len_utf8();
        if byte >= name_start {
            add_mark(&mut name_marks, byte - name_start..end - name_start);
        } else if end <= folder_len {
            add_mark(&mut folder_marks, byte..end);
        }
    }
    Row {
        path: file.path.clone(),
        name: file.name().to_string().into(),
        folder: file.folder().to_string().into(),
        name_marks,
        folder_marks,
        note: None,
    }
}

/// Adds `range` to `marks`, joining it to the last when they touch.
fn add_mark(marks: &mut Vec<Range<usize>>, range: Range<usize>) {
    match marks.last_mut() {
        Some(last) if last.end == range.start => last.end = range.end,
        _ => marks.push(range),
    }
}

/// Splits a line number typed after the name, as in `main.rs:42` (or
/// `main.rs:42:7`, whose column is not used), off the name.
fn split_line(text: &str) -> (&str, Option<u32>) {
    let text = text.trim();
    // A colon typed on the way to a number.
    let text = text.strip_suffix(':').unwrap_or(text);
    let mut rest = text;
    let mut line = None;
    for _ in 0..2 {
        let Some((head, tail)) = rest.rsplit_once(':') else {
            break;
        };
        if tail.is_empty() || !tail.bytes().all(|byte| byte.is_ascii_digit()) {
            break;
        }
        line = tail.parse::<u32>().ok().filter(|&line| line > 0);
        rest = head;
    }
    match line {
        Some(line) => (rest.trim_end(), Some(line)),
        None => (text, None),
    }
}

// ---- ranking ----------------------------------------------------------------

const MATCH: i32 = 16;
/// A letter that starts the path, or one of its folders or its name.
const BOUNDARY_PATH: i32 = 12;
/// A letter after `_`, `-`, `.` or a space.
const BOUNDARY_WORD: i32 = 10;
/// A capital after a small letter, or a digit after a letter.
const BOUNDARY_CAMEL: i32 = 8;
/// A letter found right after the one before it.
const CONSECUTIVE: i32 = 6;
const GAP_START: i32 = 3;
const GAP_EXTEND: i32 = 1;
/// A word found within the file's own name, rather than spread over its
/// folders.
const IN_NAME: i32 = 40;
/// The file opened last gets this much more, ones before it a little less.
const RECENT: i32 = 24;
const NONE: i32 = i32::MIN / 4;

/// A file whose path fits what was typed.
#[derive(Debug, PartialEq)]
struct Found {
    /// Which list it is in, and where in it.
    list: usize,
    file: usize,
    /// The characters of its relative path the letters typed were found
    /// at, counted in chars, in order.
    at: Vec<usize>,
}

/// Lower case, one char for one, so positions stay put.
fn fold(letter: char) -> char {
    if letter.is_ascii() {
        letter.to_ascii_lowercase()
    } else {
        letter.to_lowercase().next().unwrap_or(letter)
    }
}

/// What a letter at `at` in `text` is worth for where it stands.
fn bonus(text: &[char], at: usize) -> i32 {
    let Some(&before) = at.checked_sub(1).and_then(|before| text.get(before)) else {
        return BOUNDARY_PATH;
    };
    let here = text[at];
    match before {
        '/' | '\\' => BOUNDARY_PATH,
        '_' | '-' | '.' | ' ' => BOUNDARY_WORD,
        _ if before.is_lowercase() && here.is_uppercase() => BOUNDARY_CAMEL,
        _ if before.is_alphabetic() && here.is_ascii_digit() => BOUNDARY_CAMEL,
        _ => 0,
    }
}

/// Whether `text` holds the letters of `word` in order.
fn holds_in_order(text: &str, word: &[char]) -> bool {
    let mut letters = word.iter();
    let Some(mut wanted) = letters.next() else {
        return true;
    };
    for letter in text.chars() {
        if fold(letter) == *wanted {
            match letters.next() {
                Some(next) => wanted = next,
                None => return true,
            }
        }
    }
    false
}

/// Buffers reused from one file to the next.
#[derive(Default)]
struct Scratch {
    text: Vec<char>,
    lower: Vec<char>,
    score: Vec<i32>,
    from: Vec<usize>,
}

/// The best way to find the letters of `word` in order in the path held in
/// `scratch`, from char `start` on: its score, with where each letter was
/// found added to `at` when it is given. Letters at the start of a part of
/// the path, of a word or of a capital in it, and letters together, are
/// worth more; gaps between them cost.
fn fit(
    word: &[char],
    scratch: &mut Scratch,
    start: usize,
    at: Option<&mut Vec<usize>>,
) -> Option<i32> {
    let n = scratch.text.len();
    let m = word.len();
    if m == 0 {
        return Some(0);
    }
    if n < start + m {
        return None;
    }
    // `score[i * n + j]`: the best score for the first `i + 1` letters with
    // letter `i` at char `j`; `from` is where letter `i - 1` was then.
    scratch.score.clear();
    scratch.score.resize(m * n, NONE);
    scratch.from.clear();
    scratch.from.resize(m * n, 0);
    for (i, &letter) in word.iter().enumerate() {
        let row = i * n;
        // The best score for the letter before ending two or more chars
        // back, less the gap from there to here.
        let mut gap = NONE;
        let mut gap_from = 0;
        for j in start + i..n {
            if i > 0 && j >= 2 {
                let after_gap = scratch.score[row - n + j - 2] - GAP_START;
                if after_gap > gap - GAP_EXTEND {
                    gap = after_gap;
                    gap_from = j - 2;
                } else {
                    gap -= GAP_EXTEND;
                }
            }
            if scratch.lower[j] != letter {
                continue;
            }
            let bonus = bonus(&scratch.text, j);
            if i == 0 {
                // Where the word starts counts double.
                scratch.score[j] = MATCH + 2 * bonus;
                continue;
            }
            let before = scratch.score[row - n + j - 1];
            let together = if before > NONE / 2 {
                before + (CONSECUTIVE - bonus).max(0)
            } else {
                NONE
            };
            let (best, from) = if together >= gap {
                (together, j - 1)
            } else {
                (gap, gap_from)
            };
            if best > NONE / 2 {
                scratch.score[row + j] = best + MATCH + bonus;
                scratch.from[row + j] = from;
            }
        }
    }
    let last = (m - 1) * n;
    let mut end = 0;
    for j in 1..n {
        if scratch.score[last + j] > scratch.score[last + end] {
            end = j;
        }
    }
    let best = scratch.score[last + end];
    if best <= NONE / 2 {
        return None;
    }
    if let Some(at) = at {
        let mut j = end;
        for i in (0..m).rev() {
            at.push(j);
            j = scratch.from[i * n + j];
        }
    }
    Some(best)
}

/// How well `file`'s path fits every word, each found in the file's own
/// name if it can be (unless it names folders, with a `/`), or else
/// anywhere in its path.
fn score_file(
    file: &Indexed,
    words: &[Vec<char>],
    scratch: &mut Scratch,
    mut at: Option<&mut Vec<usize>>,
) -> Option<i32> {
    scratch.text.clear();
    scratch.text.extend(file.relative.chars());
    scratch.lower.clear();
    scratch.lower.extend(scratch.text.iter().map(|&letter| fold(letter)));
    let name_start = scratch.text.len() - file.name().chars().count();
    let mut total = 0;
    for word in words {
        let in_name = if word.contains(&'/') {
            None
        } else {
            fit(word, scratch, name_start, at.as_deref_mut())
        };
        total += match in_name {
            Some(score) => score + IN_NAME,
            None => fit(word, scratch, 0, at.as_deref_mut())?,
        };
    }
    Some(total)
}

/// The files in `lists` whose paths fit every word of `query`, best first,
/// at most `limit` of them. `recency` gives how many files were opened
/// since each file opened lately, which lifts it a little. Gives up,
/// empty, once `stop` is set.
fn rank(
    lists: &[&[Indexed]],
    query: &str,
    recency: &HashMap<PathBuf, usize>,
    limit: usize,
    stop: &AtomicBool,
) -> Vec<Found> {
    let words: Vec<Vec<char>> = query
        .split_whitespace()
        .map(|word| {
            word.chars()
                .map(|letter| if letter == '\\' { '/' } else { fold(letter) })
                .collect()
        })
        .collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut scratch = Scratch::default();
    let mut found: Vec<(i32, usize, usize)> = Vec::new();
    for (list, files) in lists.iter().enumerate() {
        for (index, file) in files.iter().enumerate() {
            if index % 4096 == 0 && stop.load(Ordering::Relaxed) {
                return Vec::new();
            }
            if !words.iter().all(|word| holds_in_order(&file.relative, word)) {
                continue;
            }
            let Some(score) = score_file(file, &words, &mut scratch, None) else {
                continue;
            };
            let lift = recency
                .get(&file.path)
                .map_or(0, |&age| (RECENT - 2 * age as i32).max(0));
            found.push((score + lift, list, index));
        }
    }
    let file = |&(_, list, index): &(i32, usize, usize)| &lists[list][index];
    // Best first; then shorter paths, then in path order.
    let order = |a: &(i32, usize, usize), b: &(i32, usize, usize)| {
        b.0.cmp(&a.0)
            .then_with(|| file(a).relative.len().cmp(&file(b).relative.len()))
            .then_with(|| file(a).relative.cmp(&file(b).relative))
    };
    if found.len() > limit {
        found.select_nth_unstable_by(limit, order);
        found.truncate(limit);
    }
    found.sort_unstable_by(order);
    found
        .into_iter()
        .map(|(_, list, index)| {
            let mut at = Vec::new();
            score_file(&lists[list][index], &words, &mut scratch, Some(&mut at));
            at.sort_unstable();
            at.dedup();
            Found {
                list,
                file: index,
                at,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(paths: &[&str]) -> Vec<Indexed> {
        paths
            .iter()
            .map(|path| Indexed::new(Path::new("/w"), path))
            .collect()
    }

    /// The paths `query` finds among `paths`, best first.
    fn ranked(paths: &[&str], query: &str) -> Vec<String> {
        ranked_after(paths, query, &[])
    }

    /// As [`ranked`], with `opened` the files opened lately, the latest
    /// first.
    fn ranked_after(paths: &[&str], query: &str, opened: &[&str]) -> Vec<String> {
        let files = files(paths);
        let recency = opened
            .iter()
            .enumerate()
            .map(|(age, path)| (Path::new("/w").join(path), age))
            .collect();
        rank(&[&files], query, &recency, 50, &AtomicBool::new(false))
            .into_iter()
            .map(|found| files[found.file].relative.clone())
            .collect()
    }

    #[test]
    fn letters_in_order_find_files() {
        let paths = [
            "src/workspace.rs",
            "src/file_view.rs",
            "src/agent/view.rs",
            "README.md",
        ];
        assert_eq!(ranked(&paths, "wsp"), vec!["src/workspace.rs"]);
        assert_eq!(ranked(&paths, "readme"), vec!["README.md"]);
        assert!(ranked(&paths, "zzz").is_empty());
        // Letters out of order do not fit.
        assert!(ranked(&paths, "psw").is_empty());
        assert!(ranked(&paths, "   ").is_empty());
    }

    #[test]
    fn names_beat_folders_and_word_starts_beat_middles() {
        let paths = ["src/review/mod.rs", "src/agent/view.rs", "src/overview.rs"];
        // `view.rs` starts with it; `overview.rs` has it in the middle;
        // `review/mod.rs` has it only in a folder.
        assert_eq!(
            ranked(&paths, "view"),
            vec!["src/agent/view.rs", "src/overview.rs", "src/review/mod.rs"]
        );
        // Initials of the words in a name.
        let paths = ["src/file_view.rs", "src/fiveish.rs"];
        assert_eq!(ranked(&paths, "fv")[0], "src/file_view.rs");
        let paths = ["src/main.rs", "src/domain.rs"];
        assert_eq!(ranked(&paths, "main"), vec!["src/main.rs", "src/domain.rs"]);
    }

    #[test]
    fn folders_can_be_named_and_words_each_fit() {
        let paths = ["src/agent/view.rs", "src/file_view.rs", "docs/agent.md"];
        assert_eq!(ranked(&paths, "agent/view"), vec!["src/agent/view.rs"]);
        assert_eq!(ranked(&paths, "agview"), vec!["src/agent/view.rs"]);
        assert_eq!(ranked(&paths, "view agent"), vec!["src/agent/view.rs"]);
        // Case does not matter.
        assert_eq!(ranked(&paths, "AGENT.md"), vec!["docs/agent.md"]);
    }

    #[test]
    fn equal_fits_go_shortest_first_and_files_opened_lately_rise() {
        let paths = ["a/b/c/main.rs", "main.rs", "x/main.rs"];
        assert_eq!(
            ranked(&paths, "main"),
            vec!["main.rs", "x/main.rs", "a/b/c/main.rs"]
        );
        assert_eq!(
            ranked_after(&paths, "main", &["a/b/c/main.rs"]),
            vec!["a/b/c/main.rs", "main.rs", "x/main.rs"]
        );
        // They rise, but not over a much better fit.
        let paths = ["src/view.rs", "src/vxixexw.rs"];
        assert_eq!(
            ranked_after(&paths, "view", &["src/vxixexw.rs"]),
            vec!["src/view.rs", "src/vxixexw.rs"]
        );
    }

    #[test]
    fn found_letters_are_marked_in_the_name_and_folder() {
        let files = files(&["src/file_view.rs"]);
        let found = rank(&[&files], "fv", &HashMap::new(), 5, &AtomicBool::new(false));
        let row = row_for(&files[0], &found[0].at);
        assert_eq!(row.name.as_ref(), "file_view.rs");
        assert_eq!(row.name_marks, vec![0..1, 5..6]);
        assert!(row.folder_marks.is_empty());

        let found = rank(&[&files], "srcfile", &HashMap::new(), 5, &AtomicBool::new(false));
        let row = row_for(&files[0], &found[0].at);
        assert_eq!(row.folder.as_ref(), "src");
        assert_eq!(row.folder_marks, vec![0..3]);
        assert_eq!(row.name_marks, vec![0..4]);

        // Marks are byte ranges, whole characters even past ASCII.
        let files = super::tests::files(&["docs/résumé.md"]);
        let found = rank(&[&files], "sum", &HashMap::new(), 5, &AtomicBool::new(false));
        let row = row_for(&files[0], &found[0].at);
        assert_eq!(row.name_marks, vec![3..6]);
        assert_eq!(&row.name[3..6], "sum");
    }

    #[test]
    fn several_lists_are_ranked_together() {
        let listed = files(&["src/main.rs"]);
        let extra = files(&[".env.local"]);
        let found = rank(
            &[&extra, &listed],
            "env",
            &HashMap::new(),
            5,
            &AtomicBool::new(false),
        );
        assert_eq!((found[0].list, found[0].file), (0, 0));
    }

    #[test]
    fn a_stopped_search_finds_nothing() {
        let files = files(&["a.rs"]);
        assert!(rank(&[&files], "a", &HashMap::new(), 5, &AtomicBool::new(true)).is_empty());
    }

    #[test]
    fn lines_are_split_off_names() {
        assert_eq!(split_line("main.rs:42"), ("main.rs", Some(42)));
        assert_eq!(split_line("main.rs:42:7"), ("main.rs", Some(42)));
        assert_eq!(split_line("  main.rs:42  "), ("main.rs", Some(42)));
        assert_eq!(split_line("main.rs:"), ("main.rs", None));
        assert_eq!(split_line(":42"), ("", Some(42)));
        assert_eq!(split_line("main.rs"), ("main.rs", None));
        assert_eq!(split_line("main.rs:x"), ("main.rs:x", None));
        assert_eq!(split_line("main.rs:0"), ("main.rs:0", None));
        assert_eq!(split_line(""), ("", None));
    }
}
