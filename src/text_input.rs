//! A minimal text field (search boxes): one line, or one that wraps and
//! grows with what is typed into it.

use std::ops::Range;

use gpui::{
    actions, div, fill, point, prelude::*, relative, size, App, AvailableSpace, Bounds,
    ClipboardItem, ContentMask, Context, CursorStyle, DispatchPhase, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    GlobalElementId, KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PaintQuad, Pixels, Point, ScrollWheelEvent, SharedString, Style, TextAlign,
    TextRun, TextStyle, UTF16Selection, UnderlineStyle, Window, WrappedLine,
};

use crate::platform::keys;
use crate::scale::px;
use crate::selection::{self, Unit};
use crate::theme;

actions!(
    text_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        DeleteToStart,
        DeleteWordBack,
        DeleteWordForward,
        Paste,
        Cut,
        Copy,
        Submit,
        Cancel,
        MoveDown,
        MoveUp,
        SelectDown,
        SelectUp,
        Newline,
        Indent,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        Undo,
        Redo,
    ]
);

/// How many rows a wrapping field shows before it scrolls instead of growing.
const MAX_ROWS: usize = 6;
/// How many changes a field remembers to undo.
const UNDO_LIMIT: usize = 200;
/// What Tab types, and what a pasted tab becomes.
const INDENT: &str = "    ";
/// How far a selection reaches past the end of a line whose break it holds.
const LINE_BREAK_WIDTH: f32 = 4.;

pub fn bind_keys(cx: &mut App) {
    let ctx = Some("TextInput");
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, ctx),
        KeyBinding::new("delete", Delete, ctx),
        KeyBinding::new("left", Left, ctx),
        KeyBinding::new("right", Right, ctx),
        KeyBinding::new("shift-left", SelectLeft, ctx),
        KeyBinding::new("shift-right", SelectRight, ctx),
        KeyBinding::new(keys("cmd-a", "ctrl-a"), SelectAll, ctx),
        KeyBinding::new(keys("cmd-v", "ctrl-v"), Paste, ctx),
        KeyBinding::new(keys("cmd-c", "ctrl-c"), Copy, ctx),
        KeyBinding::new(keys("cmd-x", "ctrl-x"), Cut, ctx),
        KeyBinding::new("home", Home, ctx),
        KeyBinding::new("end", End, ctx),
        KeyBinding::new(keys("cmd-left", "ctrl-left"), Home, ctx),
        KeyBinding::new(keys("cmd-right", "ctrl-right"), End, ctx),
        KeyBinding::new("ctrl-e", End, ctx),
        KeyBinding::new("ctrl-backspace", DeleteWordBack, ctx),
        KeyBinding::new("ctrl-delete", DeleteWordForward, ctx),
        KeyBinding::new("ctrl-u", DeleteToStart, ctx),
        KeyBinding::new("enter", Submit, ctx),
        KeyBinding::new("escape", Cancel, ctx),
        KeyBinding::new("down", MoveDown, ctx),
        KeyBinding::new("up", MoveUp, ctx),
        KeyBinding::new(keys("cmd-z", "ctrl-z"), Undo, ctx),
        KeyBinding::new(keys("cmd-shift-z", "ctrl-shift-z"), Redo, ctx),
    ]);
    if cfg!(target_os = "macos") {
        cx.bind_keys([
            // The Mac's Emacs-style line start; on Windows Ctrl+A selects all.
            KeyBinding::new("ctrl-a", Home, ctx),
            // The Mac's own word and line deleting, beside Ctrl's.
            KeyBinding::new("alt-backspace", DeleteWordBack, ctx),
            KeyBinding::new("alt-delete", DeleteWordForward, ctx),
            KeyBinding::new("cmd-backspace", DeleteToStart, ctx),
            // Option and the arrows go a word at a time.
            KeyBinding::new("alt-left", WordLeft, ctx),
            KeyBinding::new("alt-right", WordRight, ctx),
            KeyBinding::new("alt-shift-left", SelectWordLeft, ctx),
            KeyBinding::new("alt-shift-right", SelectWordRight, ctx),
        ]);
    } else {
        cx.bind_keys([KeyBinding::new("ctrl-y", Redo, ctx)]);
    }
    // Only a field that wraps has lines to break, indent and select across.
    let ctx = Some("TextInput && multiline");
    cx.bind_keys([
        KeyBinding::new("shift-enter", Newline, ctx),
        KeyBinding::new("alt-enter", Newline, ctx),
        KeyBinding::new("tab", Indent, ctx),
        KeyBinding::new("shift-down", SelectDown, ctx),
        KeyBinding::new("shift-up", SelectUp, ctx),
    ]);
}

/// Clipboard text as a field takes it. One that wraps keeps the line breaks
/// and the indentation; a single line gets it all on that line.
fn pasted(text: &str, multiline: bool) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    if multiline {
        // A copied line usually brings its line break along.
        text.trim_end_matches('\n').replace('\t', INDENT)
    } else {
        text.replace('\n', " ")
    }
}

/// A line break at `offset` that carries on the indentation of its line.
fn line_break_at(content: &str, offset: usize) -> String {
    let line = &content[line_start(content, offset)..offset];
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    format!("\n{}", &line[..indent])
}

/// Where the line holding `offset` begins.
fn line_start(content: &str, offset: usize) -> usize {
    content[..offset].rfind('\n').map_or(0, |at| at + 1)
}

/// Where the line holding `offset` ends, before its line break.
fn line_end(content: &str, offset: usize) -> usize {
    content[offset..]
        .find('\n')
        .map_or(content.len(), |at| offset + at)
}

/// What a character is to deleting a word at a time: letters, digits and
/// underscores make up words, and a run of other marks counts as one too.
#[derive(Clone, Copy, PartialEq)]
enum CharKind {
    Space,
    Word,
    Mark,
}

fn char_kind(c: char) -> CharKind {
    if c.is_whitespace() {
        CharKind::Space
    } else if c.is_alphanumeric() || c == '_' {
        CharKind::Word
    } else {
        CharKind::Mark
    }
}

/// Where the word before `offset` begins: back over the spaces before it,
/// then over the run of word characters or of marks before them. A line
/// break is taken on its own, and the spaces before one go without it.
fn word_start(content: &str, offset: usize) -> usize {
    let mut chars = content[..offset].char_indices().rev().peekable();
    if let Some(&(at, '\n')) = chars.peek() {
        return at;
    }
    let mut start = offset;
    while let Some(&(at, c)) = chars.peek() {
        if c == '\n' || char_kind(c) != CharKind::Space {
            break;
        }
        start = at;
        chars.next();
    }
    let Some(&(_, first)) = chars.peek() else {
        return start;
    };
    if first == '\n' {
        return start;
    }
    let kind = char_kind(first);
    for (at, c) in chars {
        if char_kind(c) != kind {
            break;
        }
        start = at;
    }
    start
}

/// Where the word after `offset` ends: the same as `word_start`, forward.
fn word_end(content: &str, offset: usize) -> usize {
    let mut chars = content[offset..]
        .char_indices()
        .map(|(at, c)| (offset + at, c))
        .peekable();
    if let Some(&(at, '\n')) = chars.peek() {
        return at + 1;
    }
    let mut end = offset;
    while let Some(&(at, c)) = chars.peek() {
        if c == '\n' || char_kind(c) != CharKind::Space {
            break;
        }
        end = at + c.len_utf8();
        chars.next();
    }
    let Some(&(_, first)) = chars.peek() else {
        return end;
    };
    if first == '\n' {
        return end;
    }
    let kind = char_kind(first);
    for (at, c) in chars {
        if char_kind(c) != kind {
            break;
        }
        end = at + c.len_utf8();
    }
    end
}

/// Where Option+Left lands from `offset`, as on a Mac: back past the spaces,
/// marks and line breaks before it, then to the start of the word there.
fn previous_word_start(content: &str, offset: usize) -> usize {
    let mut start = offset;
    let mut in_word = false;
    for (at, c) in content[..offset].char_indices().rev() {
        let word = char_kind(c) == CharKind::Word;
        if in_word && !word {
            break;
        }
        in_word |= word;
        start = at;
    }
    start
}

/// Where Option+Right lands from `offset`: the same as
/// `previous_word_start`, forward to the end of the next word.
fn next_word_end(content: &str, offset: usize) -> usize {
    let mut end = offset;
    let mut in_word = false;
    for (at, c) in content[offset..].char_indices() {
        let word = char_kind(c) == CharKind::Word;
        if in_word && !word {
            break;
        }
        in_word |= word;
        end = offset + at + c.len_utf8();
    }
    end
}

/// One row of text on screen: a whole line, or a piece of a wrapped one.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    /// The bytes of the content it shows.
    range: Range<usize>,
    /// Which line of the content it is part of, and where that line begins.
    line: usize,
    line_start: usize,
    /// How far into the unwrapped line the row begins.
    start_x: Pixels,
    /// Whether the line carries on in the next row.
    wraps: bool,
}

/// Adds the rows of one line: `len` bytes long, starting at `line_start`,
/// wrapped at each of `breaks` (a byte within the line and how far along it
/// that is).
fn push_rows(
    rows: &mut Vec<Row>,
    line: usize,
    line_start: usize,
    len: usize,
    breaks: impl IntoIterator<Item = (usize, Pixels)>,
) {
    let (mut start, mut start_x) = (0, px(0.));
    for (index, x) in breaks {
        rows.push(Row {
            range: line_start + start..line_start + index,
            line,
            line_start,
            start_x,
            wraps: true,
        });
        (start, start_x) = (index, x);
    }
    rows.push(Row {
        range: line_start + start..line_start + len,
        line,
        line_start,
        start_x,
        wraps: false,
    });
}

/// The row the cursor is on at `offset`. Where a line wraps, that is the
/// start of the lower row rather than the end of the upper one.
fn row_for(rows: &[Row], offset: usize) -> usize {
    rows.iter()
        .rposition(|row| row.range.start <= offset)
        .unwrap_or(0)
}

/// The text as it was last laid out.
struct Layout {
    lines: Vec<WrappedLine>,
    /// Never empty: an empty field has one empty row.
    rows: Vec<Row>,
    line_height: Pixels,
}

impl Layout {
    fn height(&self) -> Pixels {
        self.line_height * self.rows.len() as f32
    }

    /// How far along row `row` the byte at `offset` is.
    fn x_in_row(&self, row: usize, offset: usize) -> Pixels {
        let row = &self.rows[row];
        let Some(line) = self.lines.get(row.line) else {
            return px(0.);
        };
        let offset = offset.clamp(row.range.start, row.range.end);
        line.unwrapped_layout.x_for_index(offset - row.line_start) - row.start_x
    }

    /// Where the cursor sits at `offset`, from the top left of the text.
    fn position(&self, offset: usize) -> Point<Pixels> {
        let row = row_for(&self.rows, offset);
        point(self.x_in_row(row, offset), self.line_height * row as f32)
    }

    /// The byte nearest to `x` along row `row`.
    fn offset_at(&self, row: usize, x: Pixels) -> usize {
        let row = &self.rows[row.min(self.rows.len() - 1)];
        let Some(line) = self.lines.get(row.line) else {
            return row.range.start;
        };
        let within = line
            .unwrapped_layout
            .closest_index_for_x(x.max(px(0.)) + row.start_x);
        let offset = (row.line_start + within).clamp(row.range.start, row.range.end);
        if row.wraps && offset == row.range.end {
            // The end of a wrapped row is the start of the next one; stay
            // on this row.
            let before = &line.text[..offset - row.line_start];
            let previous = before.char_indices().next_back().map_or(0, |(at, _)| at);
            (row.line_start + previous).max(row.range.start)
        } else {
            offset
        }
    }

    /// The row under a point `y` below the top of the text.
    fn row_at(&self, y: Pixels) -> usize {
        ((y / self.line_height).floor().max(0.) as usize).min(self.rows.len() - 1)
    }
}

/// A run of edits undone as one step: typing a word, or erasing a
/// character at a time. Anything else is a step of its own.
#[derive(Clone, Copy, PartialEq)]
enum Run {
    Typing,
    Erasing,
}

/// A field's text and selection as they were, to go back to.
#[derive(Clone, Debug, PartialEq)]
struct Snapshot {
    content: String,
    selected_range: Range<usize>,
    selection_reversed: bool,
}

/// Whether typing `text` at `at` in `content` carries on the run of typing
/// before it: a space after a word starts a new step, so each word is
/// undone on its own.
fn continues_typing(content: &str, at: usize, text: &str) -> bool {
    let after_word = content[..at]
        .chars()
        .next_back()
        .is_some_and(|c| !c.is_whitespace());
    !(text.starts_with(char::is_whitespace) && after_word)
}

/// What a field held before each step, to undo, and before each step
/// undone, to redo.
#[derive(Default)]
struct History {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The run the last edit was part of; moving the cursor ends it.
    run: Option<Run>,
}

impl History {
    /// Whether an edit that puts `text` in place of `range` in `content`,
    /// as part of `run`, carries on the last step rather than making one
    /// of its own.
    fn continues(&self, content: &str, range: &Range<usize>, text: &str, run: Option<Run>) -> bool {
        run.is_some()
            && run == self.run
            && match run {
                Some(Run::Typing) => {
                    range.is_empty() && continues_typing(content, range.start, text)
                }
                Some(Run::Erasing) => text.is_empty(),
                None => false,
            }
    }

    /// Notes an edit about to be made as part of `run`. `before`, what the
    /// field held until then, is the step's to go back to; there is none
    /// when the edit carries on the last step.
    fn edit(&mut self, before: Option<Snapshot>, run: Option<Run>) {
        self.redo.clear();
        if let Some(before) = before {
            self.undo.push(before);
            if self.undo.len() > UNDO_LIMIT {
                self.undo.remove(0);
            }
        }
        self.run = run;
    }

    /// What to go back to from `now`, which is kept to redo.
    fn undo(&mut self, now: Snapshot) -> Option<Snapshot> {
        let before = self.undo.pop()?;
        self.redo.push(now);
        self.run = None;
        Some(before)
    }

    /// What to go forward to again from `now`, which is kept to undo.
    fn redo(&mut self, now: Snapshot) -> Option<Snapshot> {
        let after = self.redo.pop()?;
        self.undo.push(now);
        self.run = None;
        Some(after)
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

pub enum TextInputEvent {
    Changed,
    Submit,
    Cancel,
    MoveDown,
    MoveUp,
}

pub struct TextInput {
    focus_handle: FocusHandle,
    content: String,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<Layout>,
    last_bounds: Option<Bounds<Pixels>>,
    /// While the mouse is down: what the press selected, and what a drag
    /// from it goes by, a character, a word or a line at a time.
    selecting: Option<(Unit, Range<usize>)>,
    /// Wraps long text onto further rows, growing up to [`MAX_ROWS`] of
    /// them, and takes line breaks.
    multiline: bool,
    /// How far a field with more rows than it shows is scrolled.
    scroll_top: Pixels,
    /// Scroll the cursor into view at the next paint.
    reveal_cursor: bool,
    /// How far along its row the cursor was when it set off up or down, so
    /// that passing through a short row does not pull it to the left.
    column: Option<Pixels>,
    /// The steps that ⌘Z undoes and ⌘⇧Z redoes.
    history: History,
}

impl EventEmitter<TextInputEvent> for TextInput {}

impl TextInput {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content: String::new(),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            selecting: None,
            multiline: false,
            scroll_top: px(0.),
            reveal_cursor: false,
            column: None,
            history: History::default(),
        }
    }

    /// A field that wraps long text onto further rows and grows with it,
    /// then scrolls. Shift+Return breaks a line, Tab indents, and pasted
    /// text keeps its line breaks and indentation.
    pub fn multiline(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            multiline: true,
            ..Self::new(placeholder, cx)
        }
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    pub fn set_placeholder(&mut self, placeholder: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.placeholder = placeholder.into();
        cx.notify();
    }

    /// Selects the whole text, so typing replaces it.
    pub fn select_everything(&mut self, cx: &mut Context<Self>) {
        self.selection_reversed = false;
        self.selected_range = 0..self.content.len();
        self.history.run = None;
        cx.notify();
    }

    /// Types `text` at the cursor, in place of whatever is selected, as a
    /// step that can be undone.
    pub fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        self.replace(self.selected_range.clone(), text, None, cx);
    }

    /// Where the cursor is, as a byte offset into the text.
    pub fn cursor(&self) -> usize {
        self.cursor_offset()
    }

    /// Puts `text` in place of `range`, with the cursor after it, as a step
    /// that can be undone.
    pub fn replace_range(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        self.replace(range, text, None, cx);
    }

    /// Starts the field over holding `text`, with the cursor at its end and
    /// nothing to undo.
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.content = text.to_string();
        self.selected_range = text.len()..text.len();
        self.selection_reversed = false;
        self.marked_range = None;
        self.reveal_cursor = true;
        self.column = None;
        self.history.clear();
        cx.emit(TextInputEvent::Changed);
        cx.notify();
    }

    /// Empties the field, forgetting what could be undone: what was sent
    /// or searched for does not come back with ⌘Z.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.history.clear();
        if self.content.is_empty() {
            return;
        }
        self.content.clear();
        self.selected_range = 0..0;
        self.marked_range = None;
        self.scroll_top = px(0.);
        cx.emit(TextInputEvent::Changed);
        cx.notify();
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            content: self.content.clone(),
            selected_range: self.selected_range.clone(),
            selection_reversed: self.selection_reversed,
        }
    }

    /// Notes an edit about to put `text` in place of `range`, as part of
    /// `run`, so that it can be undone.
    fn record(&mut self, range: &Range<usize>, text: &str, run: Option<Run>) {
        if range.is_empty() && text.is_empty() {
            // Nothing changes, as with Backspace at the start: no step to
            // undo, and what was undone can still be redone.
            return;
        }
        let before =
            (!self.history.continues(&self.content, range, text, run)).then(|| self.snapshot());
        self.history.edit(before, run);
    }

    /// Puts `text` in place of `range`, with the cursor after it, as a step
    /// that can be undone or as part of the `run` of steps before it.
    fn replace(
        &mut self,
        range: Range<usize>,
        text: &str,
        run: Option<Run>,
        cx: &mut Context<Self>,
    ) {
        self.record(&range, text, run);
        self.splice(range, text, cx);
    }

    /// Puts `text` in place of `range`, with the cursor after it.
    fn splice(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        self.content.replace_range(range.clone(), text);
        let end = range.start + text.len();
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        self.reveal_cursor = true;
        self.column = None;
        cx.emit(TextInputEvent::Changed);
        cx.notify();
    }

    /// Puts back what the field held, from undoing or redoing.
    fn restore(&mut self, snapshot: Snapshot, cx: &mut Context<Self>) {
        self.content = snapshot.content;
        self.selected_range = snapshot.selected_range;
        self.selection_reversed = snapshot.selection_reversed;
        self.marked_range = None;
        self.reveal_cursor = true;
        self.column = None;
        cx.emit(TextInputEvent::Changed);
        cx.notify();
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        let now = self.snapshot();
        match self.history.undo(now) {
            Some(before) => self.restore(before, cx),
            // Nothing typed to undo: the window brings back a tab closed
            // by accident instead.
            None => cx.propagate(),
        }
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        let now = self.snapshot();
        if let Some(after) = self.history.redo(now) {
            self.restore(after, cx);
        }
    }

    /// The selection, or else the cursor and what lies from it to `to`.
    fn selection_or(&self, to: usize) -> Range<usize> {
        if self.selected_range.is_empty() {
            let cursor = self.cursor_offset();
            cursor.min(to)..cursor.max(to)
        } else {
            self.selected_range.clone()
        }
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx)
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), cx);
        } else {
            self.move_to(self.selected_range.end, cx)
        }
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx)
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(line_start(&self.content, self.cursor_offset()), cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(line_end(&self.content, self.cursor_offset()), cx);
    }

    /// Option+Left on a Mac: to the start of the word before the cursor.
    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(
            previous_word_start(&self.content, self.selected_range.start),
            cx,
        );
    }

    /// Option+Right on a Mac: to the end of the word after the cursor.
    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(next_word_end(&self.content, self.selected_range.end), cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(previous_word_start(&self.content, self.cursor_offset()), cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(next_word_end(&self.content, self.cursor_offset()), cx);
    }

    fn backspace(&mut self, _: &Backspace, _: &mut Window, cx: &mut Context<Self>) {
        let range = self.selection_or(self.previous_boundary(self.cursor_offset()));
        self.replace(range, "", Some(Run::Erasing), cx)
    }

    fn delete(&mut self, _: &Delete, _: &mut Window, cx: &mut Context<Self>) {
        let range = self.selection_or(self.next_boundary(self.cursor_offset()));
        self.replace(range, "", Some(Run::Erasing), cx)
    }

    fn delete_to_start(&mut self, _: &DeleteToStart, _: &mut Window, cx: &mut Context<Self>) {
        let cursor = self.cursor_offset();
        let mut start = line_start(&self.content, cursor);
        if start == cursor {
            // Nothing left on this line: take the line break before it.
            start = self.previous_boundary(cursor);
        }
        self.replace(start..cursor, "", None, cx)
    }

    /// Ctrl+Delete, and Option+Delete on a Mac: the word before the cursor,
    /// or what is selected.
    fn delete_word_back(&mut self, _: &DeleteWordBack, _: &mut Window, cx: &mut Context<Self>) {
        let range = self.selection_or(word_start(&self.content, self.cursor_offset()));
        self.replace(range, "", Some(Run::Erasing), cx)
    }

    /// Ctrl or Option with the forward Delete key: the word after the cursor.
    fn delete_word_forward(
        &mut self,
        _: &DeleteWordForward,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.selection_or(word_end(&self.content, self.cursor_offset()));
        self.replace(range, "", Some(Run::Erasing), cx)
    }

    /// What typing replaces: the text being composed, or else the selection.
    fn typing_range(&self) -> Range<usize> {
        self.marked_range
            .clone()
            .unwrap_or_else(|| self.selected_range.clone())
    }

    fn newline(&mut self, _: &Newline, _: &mut Window, cx: &mut Context<Self>) {
        let range = self.typing_range();
        let text = line_break_at(&self.content, range.start);
        self.replace(range, &text, Some(Run::Typing), cx)
    }

    fn indent(&mut self, _: &Indent, _: &mut Window, cx: &mut Context<Self>) {
        self.replace(self.typing_range(), INDENT, Some(Run::Typing), cx)
    }

    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(TextInputEvent::Submit);
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(TextInputEvent::Cancel);
    }

    /// The arrows move through the rows of the text first, and step out of
    /// the field from its first and last rows.
    fn move_down(&mut self, _: &MoveDown, _: &mut Window, cx: &mut Context<Self>) {
        match self.row_away(1) {
            Some((offset, column)) => {
                self.move_to(offset, cx);
                self.column = Some(column);
            }
            None => cx.emit(TextInputEvent::MoveDown),
        }
    }

    fn move_up(&mut self, _: &MoveUp, _: &mut Window, cx: &mut Context<Self>) {
        match self.row_away(-1) {
            Some((offset, column)) => {
                self.move_to(offset, cx);
                self.column = Some(column);
            }
            None => cx.emit(TextInputEvent::MoveUp),
        }
    }

    fn select_down(&mut self, _: &SelectDown, _: &mut Window, cx: &mut Context<Self>) {
        let landing = self.row_away(1);
        self.select_to(landing.map_or(self.content.len(), |(offset, _)| offset), cx);
        self.column = landing.map(|(_, column)| column);
    }

    fn select_up(&mut self, _: &SelectUp, _: &mut Window, cx: &mut Context<Self>) {
        let landing = self.row_away(-1);
        self.select_to(landing.map_or(0, |(offset, _)| offset), cx);
        self.column = landing.map(|(_, column)| column);
    }

    /// Where the cursor lands `rows` rows down, or up when negative, and how
    /// far along the row it is aiming for. `None` when there is no such row.
    fn row_away(&self, rows: isize) -> Option<(usize, Pixels)> {
        if !self.multiline {
            return None;
        }
        let layout = self.last_layout.as_ref()?;
        let cursor = self.cursor_offset();
        let row = row_for(&layout.rows, cursor);
        let target = row
            .checked_add_signed(rows)
            .filter(|&target| target < layout.rows.len())?;
        let column = self.column.unwrap_or_else(|| layout.x_in_row(row, cursor));
        Some((self.snap(layout.offset_at(target, column)), column))
    }

    /// An offset worked out from the last layout, made safe for the text as
    /// it is now.
    fn snap(&self, offset: usize) -> usize {
        let mut offset = offset.min(self.content.len());
        while !self.content.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    fn on_scroll_wheel(&mut self, event: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        let (Some(bounds), Some(layout)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return;
        };
        let hidden = layout.height() - bounds.size.height;
        if hidden <= px(0.) {
            return;
        }
        let moved = event.delta.pixel_delta(layout.line_height).y;
        self.scroll_top = (self.scroll_top - moved).clamp(px(0.), hidden);
        cx.stop_propagation();
        cx.notify();
    }

    /// A click puts the cursor there, a second selects the word and a third
    /// the line; Shift carries the selection there instead.
    fn on_mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let offset = self.index_for_mouse_position(event.position);
        if event.modifiers.shift {
            self.select_to(offset, cx);
            // A drag carries on from the end that stays put.
            let fixed = if self.selection_reversed {
                self.selected_range.end
            } else {
                self.selected_range.start
            };
            self.selecting = Some((Unit::Character, fixed..fixed));
            return;
        }
        let unit = Unit::for_clicks(event.click_count);
        let pressed = unit.at(&self.content, offset);
        self.selecting = Some((unit, pressed.clone()));
        self.select_range(pressed, false, cx);
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.selecting = None;
    }

    /// The mouse, still down, moved to `position`, which may be outside the
    /// field: the selection reaches from what the press took to the
    /// character, word or line there.
    fn drag_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some((unit, pressed)) = self.selecting.clone() else {
            return;
        };
        let head = unit.at(&self.content, self.index_for_mouse_position(position));
        let reversed = head.start < pressed.start;
        let range = selection::extended(&pressed, head);
        if range != self.selected_range || reversed != self.selection_reversed {
            self.select_range(range, reversed, cx);
        }
    }

    /// Selects `range`, with the cursor at its start if `reversed`,
    /// otherwise at its end.
    fn select_range(&mut self, range: Range<usize>, reversed: bool, cx: &mut Context<Self>) {
        self.selection_reversed = reversed && !range.is_empty();
        self.selected_range = range;
        self.reveal_cursor = true;
        self.column = None;
        self.history.run = None;
        cx.notify()
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let text = pasted(&text, self.multiline);
            self.replace(self.typing_range(), &text, None, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            // Nothing to copy: what is round the box may want the key, as a
            // chat does for stopping its agent.
            cx.propagate();
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(
            self.content[self.selected_range.clone()].to_string(),
        ));
    }

    fn cut(&mut self, _: &Cut, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace(self.selected_range.clone(), "", None, cx)
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        self.reveal_cursor = true;
        self.column = None;
        // Typing somewhere else is a new step.
        self.history.run = None;
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }
        let (Some(bounds), Some(layout)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        let row = layout.row_at(position.y - bounds.top() + self.scroll_top);
        self.snap(layout.offset_at(row, position.x - bounds.left()))
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.reveal_cursor = true;
        self.column = None;
        self.history.run = None;
        cx.notify()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content[..offset.min(self.content.len())]
            .char_indices()
            .next_back()
            .map(|(ix, _)| ix)
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content[offset.min(self.content.len())..]
            .chars()
            .next()
            .map(|c| offset + c.len_utf8())
            .unwrap_or(self.content.len())
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        let run = if new_text.is_empty() {
            Run::Erasing
        } else {
            Run::Typing
        };
        if self.marked_range.is_some() {
            // What an input method composed is written out: its step began
            // when the composing did.
            self.history.edit(None, Some(run));
        } else {
            self.record(&range, new_text, Some(run));
        }
        self.splice(range, new_text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        // An input method's tries are one step with what it writes out,
        // from when it began.
        if self.marked_range.is_none() {
            self.record(&range, new_text, Some(Run::Typing));
        }

        self.content =
            self.content[0..range.start].to_owned() + new_text + &self.content[range.end..];
        if !new_text.is_empty() {
            self.marked_range = Some(range.start..range.start + new_text.len());
        } else {
            self.marked_range = None;
        }
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .map(|new_range| new_range.start + range.start..new_range.end + range.end)
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        self.reveal_cursor = true;
        self.column = None;
        cx.emit(TextInputEvent::Changed);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.last_layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        let row = row_for(&layout.rows, range.start);
        let top = bounds.top() + layout.line_height * row as f32 - self.scroll_top;
        // A range that runs on past its row is cut off at the row's end.
        Some(Bounds::from_corners(
            point(bounds.left() + layout.x_in_row(row, range.start), top),
            point(
                bounds.left() + layout.x_in_row(row, range.end),
                top + layout.line_height,
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.last_bounds?.localize(&point)?;
        self.last_layout.as_ref()?;
        Some(self.offset_to_utf16(self.index_for_mouse_position(point)))
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

/// The lines of a field and the rows they fill when wrapped at `wrap_width`.
/// The placeholder never wraps.
fn shape(
    input: &TextInput,
    style: &TextStyle,
    font_size: Pixels,
    wrap_width: Option<Pixels>,
    window: &Window,
) -> (Vec<WrappedLine>, Vec<Row>) {
    let empty = input.content.is_empty();
    let (text, color): (SharedString, _) = if empty {
        (input.placeholder.clone(), theme::hsla(theme::text_faint()))
    } else {
        (input.content.clone().into(), style.color)
    };

    let run = TextRun {
        len: text.len(),
        font: style.font(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let runs: Vec<TextRun> = match input.marked_range.as_ref().filter(|_| !empty) {
        Some(marked_range) => vec![
            TextRun {
                len: marked_range.start,
                ..run.clone()
            },
            TextRun {
                len: marked_range.end - marked_range.start,
                underline: Some(UnderlineStyle {
                    color: Some(run.color),
                    thickness: px(1.0),
                    wavy: false,
                }),
                ..run.clone()
            },
            TextRun {
                len: text.len() - marked_range.end,
                ..run
            },
        ]
        .into_iter()
        .filter(|run| run.len > 0)
        .collect(),
        None => vec![run],
    };

    let wrap_width = wrap_width
        .filter(|_| input.multiline && !empty)
        .map(|width| width.max(px(1.)));
    let lines = window
        .text_system()
        .shape_text(text, font_size, &runs, wrap_width, None)
        .map(|lines| lines.into_vec())
        .unwrap_or_default();

    let mut rows = Vec::new();
    if !empty {
        let mut line_start = 0;
        for (index, line) in lines.iter().enumerate() {
            let breaks = line.wrap_boundaries().iter().map(|boundary| {
                let glyph = &line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix];
                (glyph.index, glyph.position.x)
            });
            push_rows(&mut rows, index, line_start, line.len(), breaks);
            line_start += line.len() + 1;
        }
    }
    if rows.is_empty() {
        push_rows(&mut rows, 0, 0, 0, []);
    }
    (lines, rows)
}

struct PrepaintState {
    layout: Option<Layout>,
    scroll_top: Pixels,
    cursor: Option<PaintQuad>,
    selection: Vec<PaintQuad>,
}

impl IntoElement for TextElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let line_height = window.line_height();
        if !self.input.read(cx).multiline {
            style.size.height = line_height.into();
            return (window.request_layout(style, [], cx), ());
        }

        // As tall as its rows, which depends on how wide it turns out to be.
        let input = self.input.clone();
        let text_style = window.text_style();
        let font_size = text_style.font_size.to_pixels(window.rem_size());
        let layout = window.request_measured_layout(
            style,
            move |known, available, window, cx| {
                let width = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    _ => None,
                });
                let (lines, rows) = shape(input.read(cx), &text_style, font_size, width, window);
                let width = width.unwrap_or_else(|| {
                    lines
                        .iter()
                        .map(|line| line.unwrapped_layout.width)
                        .max()
                        .unwrap_or_default()
                });
                size(width, line_height * rows.len().min(MAX_ROWS) as f32)
            },
        );
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let selected = input.selected_range.clone();
        let cursor = input.cursor_offset();
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();

        let (lines, rows) = shape(input, &style, font_size, Some(bounds.size.width), window);
        let layout = Layout {
            lines,
            rows,
            line_height,
        };

        // Keep within the text, and bring the cursor into view if it moved.
        let hidden = (layout.height() - bounds.size.height).max(px(0.));
        let mut scroll_top = input.scroll_top;
        if input.reveal_cursor {
            let top = layout.position(cursor).y;
            scroll_top = scroll_top
                .min(top)
                .max(top + line_height - bounds.size.height);
        }
        let scroll_top = scroll_top.clamp(px(0.), hidden);
        let origin = point(bounds.left(), bounds.top() - scroll_top);

        let mut selection = Vec::new();
        for (index, row) in layout.rows.iter().enumerate() {
            let start = selected.start.max(row.range.start);
            let end = selected.end.min(row.range.end);
            // The line break after the row is part of the selection.
            let through = !row.wraps && selected.end > row.range.end;
            if start > end || (start == end && !through) {
                continue;
            }
            let top = origin.y + line_height * index as f32;
            let mut right = layout.x_in_row(index, end);
            if through {
                right += px(LINE_BREAK_WIDTH);
            }
            selection.push(fill(
                Bounds::from_corners(
                    point(origin.x + layout.x_in_row(index, start), top),
                    point(origin.x + right, top + line_height),
                ),
                theme::selection(),
            ));
        }
        let cursor = selected.is_empty().then(|| {
            let at = layout.position(cursor);
            fill(
                Bounds::new(
                    point(origin.x + at.x, origin.y + at.y + px(1.)),
                    size(px(1.5), line_height - px(2.)),
                ),
                theme::accent(),
            )
        });
        PrepaintState {
            layout: Some(layout),
            scroll_top,
            cursor,
            selection,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        // A drag goes on selecting wherever the pointer goes, past the
        // field's edges too, until the button comes up.
        if self.input.read(cx).selecting.is_some() {
            let input = self.input.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                input.update(cx, |input, cx| {
                    if event.pressed_button == Some(MouseButton::Left) {
                        input.drag_to(event.position, cx);
                    } else {
                        // Let go of outside the window.
                        input.selecting = None;
                    }
                });
            });
        }
        let layout = prepaint.layout.take().unwrap();
        let scroll_top = prepaint.scroll_top;
        let line_height = layout.line_height;

        // Rows scrolled out of the field are not drawn over what is around it.
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for selection in prepaint.selection.drain(..) {
                window.paint_quad(selection);
            }
            let mut top = bounds.top() - scroll_top;
            for line in &layout.lines {
                line.paint(
                    point(bounds.left(), top),
                    line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                )
                .ok();
                top += line_height * (line.wrap_boundaries().len() + 1) as f32;
            }
            if focus_handle.is_focused(window) {
                if let Some(cursor) = prepaint.cursor.take() {
                    window.paint_quad(cursor);
                }
            }
        });

        self.input.update(cx, |input, _cx| {
            input.last_layout = Some(layout);
            input.last_bounds = Some(bounds);
            input.scroll_top = scroll_top;
            input.reveal_cursor = false;
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .key_context(if self.multiline {
                "TextInput multiline"
            } else {
                "TextInput"
            })
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::delete_to_start))
            .on_action(cx.listener(Self::delete_word_back))
            .on_action(cx.listener(Self::delete_word_forward))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::move_down))
            .on_action(cx.listener(Self::move_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::newline))
            .on_action(cx.listener(Self::indent))
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .line_height(px(20.))
            .child(TextElement { input: cx.entity() })
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_text_keeps_its_lines_only_where_they_fit() {
        let copied = "fn main() {\r\n\tlet x = 1;\r\n}\r\n";
        assert_eq!(
            pasted(copied, true),
            "fn main() {\n    let x = 1;\n}"
        );
        assert_eq!(pasted("  indented\n    more", true), "  indented\n    more");
        // A single line has nowhere to put a line break.
        assert_eq!(pasted("one\ntwo\r\nthree", false), "one two three");
    }

    #[test]
    fn a_new_line_carries_on_the_indentation() {
        let content = "first\n    second line\n\tthird";
        assert_eq!(line_break_at(content, 5), "\n");
        assert_eq!(line_break_at(content, content.find(" line").unwrap()), "\n    ");
        assert_eq!(line_break_at(content, content.len()), "\n\t");
        // Only the indentation before the cursor is there to carry on.
        assert_eq!(line_break_at(content, 8), "\n  ");
    }

    #[test]
    fn a_word_is_deleted_with_the_spaces_before_it() {
        let back = |content: &str| {
            let start = word_start(content, content.len());
            format!("{}|", &content[..start])
        };
        assert_eq!(back("fix the parser"), "fix the |");
        assert_eq!(back("fix the parser  "), "fix the |");
        assert_eq!(back("open view.rs"), "open view.|");
        assert_eq!(back("call foo();"), "call foo|");
        assert_eq!(back("snake_case_name"), "|");
        assert_eq!(back("héllo wörld"), "héllo |");
        assert_eq!(back(""), "|");
        // A line break goes on its own, and spaces before one without it.
        assert_eq!(back("first\n"), "first|");
        assert_eq!(back("first\n   "), "first\n|");
    }

    #[test]
    fn a_word_after_the_cursor_is_deleted_the_same_way() {
        let forward = |content: &str| {
            let end = word_end(content, 0);
            format!("|{}", &content[end..])
        };
        assert_eq!(forward("fix the parser"), "| the parser");
        assert_eq!(forward("  the parser"), "| parser");
        assert_eq!(forward("();"), "|");
        assert_eq!(forward("\nnext"), "|next");
        assert_eq!(forward("   \nnext"), "|\nnext");
        assert_eq!(forward("wörld!"), "|!");
        assert_eq!(forward(""), "|");
    }

    #[test]
    fn option_and_the_arrows_go_a_word_at_a_time() {
        let left = |content: &str, from: usize| {
            let at = previous_word_start(content, from);
            format!("{}|{}", &content[..at], &content[at..])
        };
        let right = |content: &str, from: usize| {
            let at = next_word_end(content, from);
            format!("{}|{}", &content[..at], &content[at..])
        };
        assert_eq!(left("fix the parser", 14), "fix the |parser");
        assert_eq!(left("fix the parser", 8), "fix |the parser");
        // From inside a word, to its start.
        assert_eq!(left("fix the parser", 10), "fix the |parser");
        // Marks and line breaks are passed over, as spaces are.
        assert_eq!(left("call foo();", 11), "call |foo();");
        assert_eq!(left("open view.rs", 12), "open view.|rs");
        assert_eq!(left("first\nsecond", 6), "|first\nsecond");
        assert_eq!(left("héllo wörld", "héllo wörld".len()), "héllo |wörld");
        assert_eq!(left("  ", 2), "|  ");
        assert_eq!(left("", 0), "|");

        assert_eq!(right("fix the parser", 0), "fix| the parser");
        assert_eq!(right("fix the parser", 3), "fix the| parser");
        assert_eq!(right("fix the parser", 5), "fix the| parser");
        assert_eq!(right("();x", 0), "();x|");
        assert_eq!(right("end\n  next", 3), "end\n  next|");
        assert_eq!(right("wörld!", 0), "wörld|!");
        assert_eq!(right("tail ", 4), "tail |");
    }

    /// A field's text and its history, edited at the end as typing there
    /// edits it.
    #[derive(Default)]
    struct Field {
        text: String,
        history: History,
    }

    impl Field {
        fn snapshot(&self) -> Snapshot {
            let end = self.text.len();
            Snapshot {
                content: self.text.clone(),
                selected_range: end..end,
                selection_reversed: false,
            }
        }

        fn edit(&mut self, range: Range<usize>, text: &str, run: Option<Run>) {
            if range.is_empty() && text.is_empty() {
                return;
            }
            let before =
                (!self.history.continues(&self.text, &range, text, run)).then(|| self.snapshot());
            self.history.edit(before, run);
            self.text.replace_range(range, text);
        }

        fn type_out(&mut self, text: &str) {
            for c in text.chars() {
                let end = self.text.len();
                self.edit(end..end, &c.to_string(), Some(Run::Typing));
            }
        }

        fn erase(&mut self, characters: usize) {
            for _ in 0..characters {
                let end = self.text.len();
                let start = self.text.char_indices().next_back().map_or(0, |(at, _)| at);
                self.edit(start..end, "", Some(Run::Erasing));
            }
        }

        fn undo(&mut self) -> Option<String> {
            let before = self.history.undo(self.snapshot())?;
            self.text = before.content;
            Some(self.text.clone())
        }

        fn redo(&mut self) -> Option<String> {
            let after = self.history.redo(self.snapshot())?;
            self.text = after.content;
            Some(self.text.clone())
        }
    }

    #[test]
    fn typing_is_undone_a_word_at_a_time_and_redone() {
        let mut field = Field::default();
        field.type_out("fix the bug");
        assert_eq!(field.undo().as_deref(), Some("fix the"));
        assert_eq!(field.undo().as_deref(), Some("fix"));
        assert_eq!(field.undo().as_deref(), Some(""));
        assert_eq!(field.undo(), None);
        assert_eq!(field.redo().as_deref(), Some("fix"));
        assert_eq!(field.redo().as_deref(), Some("fix the"));
        assert_eq!(field.redo().as_deref(), Some("fix the bug"));
        assert_eq!(field.redo(), None);

        // Something new forgets what was undone.
        field.undo();
        field.type_out("!");
        assert_eq!(field.text, "fix the!");
        assert_eq!(field.redo(), None);
        assert_eq!(field.undo().as_deref(), Some("fix the"));
    }

    #[test]
    fn erasing_is_one_step_and_moving_ends_a_run() {
        let mut field = Field::default();
        field.type_out("hello");
        field.erase(3);
        assert_eq!(field.text, "he");
        assert_eq!(field.undo().as_deref(), Some("hello"));
        assert_eq!(field.undo().as_deref(), Some(""));

        let mut field = Field::default();
        field.type_out("ab");
        // The cursor went somewhere and came back.
        field.history.run = None;
        field.type_out("cd");
        assert_eq!(field.undo().as_deref(), Some("ab"));

        // A paste is a step of its own, even in the middle of typing.
        let mut field = Field::default();
        field.type_out("see ");
        field.edit(4..4, "log.txt", None);
        field.type_out("now");
        assert_eq!(field.undo().as_deref(), Some("see log.txt"));
        assert_eq!(field.undo().as_deref(), Some("see "));
    }

    #[test]
    fn deleting_nothing_is_not_a_step() {
        let mut field = Field::default();
        field.type_out("hello");
        // Backspace with the cursor moved to the start.
        field.history.run = None;
        field.edit(0..0, "", Some(Run::Erasing));
        field.history.run = None;
        field.type_out("!");
        assert_eq!(field.undo().as_deref(), Some("hello"));
        // Nor does it forget what was undone.
        field.edit(0..0, "", Some(Run::Erasing));
        assert_eq!(field.redo().as_deref(), Some("hello!"));
        assert_eq!(field.undo().as_deref(), Some("hello"));
        assert_eq!(field.undo().as_deref(), Some(""));
        assert_eq!(field.undo(), None);
    }

    #[test]
    fn lines_start_and_end_at_their_breaks() {
        let content = "one\ntwo\n";
        assert_eq!((line_start(content, 0), line_end(content, 0)), (0, 3));
        assert_eq!((line_start(content, 3), line_end(content, 3)), (0, 3));
        assert_eq!((line_start(content, 5), line_end(content, 5)), (4, 7));
        assert_eq!((line_start(content, 8), line_end(content, 8)), (8, 8));
    }

    #[test]
    fn wrapped_lines_split_into_rows() {
        // "hello wide world" wrapped before "wide" and "world", then "ok".
        let mut rows = Vec::new();
        push_rows(&mut rows, 0, 0, 16, [(6, px(40.)), (11, px(75.))]);
        push_rows(&mut rows, 1, 17, 2, []);
        let ranges: Vec<_> = rows.iter().map(|row| row.range.clone()).collect();
        assert_eq!(ranges, vec![0..6, 6..11, 11..16, 17..19]);
        let wraps: Vec<_> = rows.iter().map(|row| row.wraps).collect();
        assert_eq!(wraps, vec![true, true, false, false]);
        assert_eq!(rows[1].start_x, px(40.));
        assert_eq!((rows[3].line, rows[3].line_start), (1, 17));

        assert_eq!(row_for(&rows, 0), 0);
        assert_eq!(row_for(&rows, 5), 0);
        // Where a line wraps, the cursor belongs to the lower row.
        assert_eq!(row_for(&rows, 6), 1);
        // The end of a line is on its last row, not the next line's first.
        assert_eq!(row_for(&rows, 16), 2);
        assert_eq!(row_for(&rows, 17), 3);
        assert_eq!(row_for(&rows, 19), 3);
    }
}
