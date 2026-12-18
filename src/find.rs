//! Find (`⌘F`) in terminals, files and chats.

use std::ops::Range;

use gpui::{
    actions, div, point, prelude::*, App, Context, Entity, EventEmitter, FocusHandle, Focusable,
    HighlightStyle, Hsla, KeyBinding, ListOffset, ListState, MouseButton, Rgba, ScrollHandle,
    SharedString, Window,
};

use crate::agent::view::TextTip;

use crate::assets::icon;
use crate::platform::keys;
use crate::scale::px;
use crate::selection::{Place, Selection};
use crate::text_input::{self, TextInput, TextInputEvent};
use crate::theme;

actions!(
    find,
    [
        Find,
        FindNext,
        FindPrevious,
        ToggleMatchCase,
        ToggleWholeWord,
        ToggleRegex,
        ReplaceAll,
    ]
);

pub fn bind_keys(cx: &mut App) {
    let bar = Some("FindBar");
    cx.bind_keys([
        KeyBinding::new(keys("cmd-f", "ctrl-shift-f"), Find, None),
        KeyBinding::new(keys("cmd-g", "f3"), FindNext, None),
        KeyBinding::new(keys("cmd-shift-g", "shift-f3"), FindPrevious, None),
        KeyBinding::new("shift-enter", FindPrevious, bar),
        // As in VS Code.
        KeyBinding::new(keys("alt-cmd-c", "alt-c"), ToggleMatchCase, bar),
        KeyBinding::new(keys("alt-cmd-w", "alt-w"), ToggleWholeWord, bar),
        KeyBinding::new(keys("alt-cmd-r", "alt-r"), ToggleRegex, bar),
        KeyBinding::new(keys("alt-cmd-enter", "ctrl-alt-enter"), ReplaceAll, bar),
    ]);
}

/// One of the toggles in a find bar or search box, as VS Code draws them:
/// a short label, lit while it is on.
pub fn toggle_button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    on: bool,
    tip: &'static str,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .tooltip(move |_, cx| cx.new(|_| TextTip(tip.into())).into())
        .h(px(20.))
        .min_w(px(22.))
        .px(px(3.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .cursor_pointer()
        .font_family(theme::MONO_FONT)
        .text_size(px(11.))
        .border_1()
        .when(on, |button| {
            button
                .bg(Rgba {
                    a: 0.22,
                    ..theme::accent()
                })
                .border_color(theme::accent())
                .text_color(theme::text())
        })
        .when(!on, |button| {
            button
                .border_color(gpui::transparent_black())
                .text_color(theme::text_faint())
                .hover(|style| style.bg(theme::bg_active()))
        })
        .child(label)
}

/// Stop counting here; nobody steps through more.
pub const MAX_MATCHES: usize = 9_999;

/// Background of the match the view is parked on, and the text over it.
pub fn current_match_colors() -> (Hsla, Hsla) {
    (gpui::rgb(0xf5c542).into(), gpui::rgb(0x15161c).into())
}

/// Background of every other match.
pub fn match_color() -> Hsla {
    gpui::rgba(0xf5c54255).into()
}

/// How a match is marked in text: the current one in its own colors.
pub fn match_style(current: bool) -> HighlightStyle {
    if current {
        let (background, text) = current_match_colors();
        HighlightStyle {
            color: Some(text),
            background_color: Some(background),
            ..Default::default()
        }
    } else {
        HighlightStyle {
            background_color: Some(match_color()),
            ..Default::default()
        }
    }
}

/// The matches of a search in text drawn in pieces, as a formatted page
/// is, for whatever draws the pieces to mark.
#[derive(Clone, Copy, Default)]
pub struct Found<'a> {
    /// Every match in order, each within one piece of text.
    pub matches: &'a [Range<Place>],
    /// The match being looked at.
    pub current: Option<usize>,
    /// Scrolls across the text at a row and piece, where that text does
    /// not wrap: the last a match was brought into view in.
    pub scroll: Option<(&'a ScrollHandle, usize, usize)>,
}

impl Found<'_> {
    /// The marks for the matches in `text`, which is piece `piece` of
    /// `row`: where each is, and its colors.
    pub fn highlights(
        &self,
        row: usize,
        piece: usize,
        text: &str,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let key = (row, piece);
        let first = self
            .matches
            .partition_point(|found| (found.start.row, found.start.piece) < key);
        self.matches[first..]
            .iter()
            .take_while(|found| (found.start.row, found.start.piece) == key)
            .enumerate()
            .filter_map(|(index, found)| {
                let range = found.start.offset..found.end.offset;
                // Found in text that has since changed.
                let fits = range.start < range.end
                    && range.end <= text.len()
                    && text.is_char_boundary(range.start)
                    && text.is_char_boundary(range.end);
                fits.then(|| (range, match_style(Some(first + index) == self.current)))
            })
            .collect()
    }

    /// What scrolls piece `piece` of `row` across, if anything does.
    pub fn scroll_for(&self, row: usize, piece: usize) -> Option<&ScrollHandle> {
        self.scroll
            .filter(|(_, at_row, at_piece)| (*at_row, *at_piece) == (row, piece))
            .map(|(scroll, _, _)| scroll)
    }
}

/// Brings a match in a virtual list into view. A row far away has to
/// be drawn before we know where the match lies within it.
#[derive(Default)]
pub struct MatchReveal {
    frames: u8,
    scroll: (ScrollHandle, Option<(usize, usize)>),
}

impl MatchReveal {
    pub fn start(&mut self) {
        self.frames = 4;
    }

    pub fn cancel(&mut self) {
        self.frames = 0;
    }

    pub fn scroll(&self) -> Option<(&ScrollHandle, usize, usize)> {
        self.scroll.1.map(|(row, piece)| (&self.scroll.0, row, piece))
    }

    /// GPUI ignores immediate redraw requests while a view is drawing.
    /// Wait until this frame has recorded the new text and scroll bounds.
    pub fn retry<T: 'static>(&self, cx: &mut Context<T>) {
        if self.frames > 0 {
            let view = cx.entity_id();
            cx.defer(move |cx| cx.notify(view));
        }
    }

    /// Called before clearing the last frame's text positions. A list item
    /// can contain several rows of text, as in a chat reply.
    pub fn take<T: 'static>(
        &mut self,
        list: &ListState,
        selection: &Selection,
        target: Option<(usize, &Range<Place>)>,
        cx: &mut Context<T>,
    ) {
        if self.frames == 0 {
            return;
        }
        let Some((item, found)) = target else {
            self.cancel();
            return;
        };
        self.frames -= 1;
        let view = list.viewport_bounds();
        let drawn = selection
            .drawn_at(found.start)
            .filter(|_| view.size.height > px(0.));
        let Some(at) = drawn else {
            // Not drawn last time: to its row first, then to the match.
            list.scroll_to(ListOffset {
                item_ix: item,
                offset_in_item: px(0.),
            });
            self.retry(cx);
            return;
        };
        // Down the page: a match out of view is brought to the middle.
        let margin = at.line_height.min(view.size.height / 4.);
        if at.origin.y < view.top() + margin
            || at.origin.y + at.line_height > view.bottom() - margin
        {
            // A bottom-aligned chat following new messages reports its
            // end, not the first visible row, as the scroll origin.
            let mut dy = at.origin.y + at.line_height / 2. - view.center().y;
            if list.logical_scroll_top().item_ix == list.item_count() {
                dy -= view.size.height;
            }
            list.scroll_by(dy);
        }
        // Across a code block too wide for the page.
        if !at.wraps {
            let piece = (found.start.row, found.start.piece);
            if self.scroll.1 != Some(piece) {
                // This block takes the handle on from the last, which goes
                // back to scrolling by itself.
                self.scroll = (ScrollHandle::new(), Some(piece));
                self.retry(cx);
                return;
            }
            let scroll = &self.scroll.0;
            let block = scroll.bounds();
            if block.size.width <= px(0.) {
                // The block has yet to be drawn with the handle.
                self.retry(cx);
                return;
            }
            let end = selection
                .drawn_at(found.end)
                .filter(|end| end.origin.y == at.origin.y)
                .map_or(at.origin.x, |end| end.origin.x);
            let edge = px(24.);
            if at.origin.x < block.left() + edge || end > block.right() - edge {
                let offset = scroll.offset();
                let x = offset.x + block.center().x - (at.origin.x + end) / 2.;
                let x = x.clamp(-scroll.max_offset().width, px(0.));
                scroll.set_offset(point(x, offset.y));
            }
        }
        self.cancel();
    }
}

/// Lowercase queries ignore case; one capital letter makes the search exact.
pub fn is_case_sensitive(query: &str) -> bool {
    query.chars().any(char::is_uppercase)
}

/// How a query is matched, as VS Code's three toggles set it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FindOptions {
    /// Only text in the same case matches. Off, a query with a capital
    /// letter in it still matches exactly.
    pub match_case: bool,
    /// Only whole words match.
    pub whole_word: bool,
    /// The query is a regular expression.
    pub regex: bool,
}

impl FindOptions {
    pub fn case_sensitive(&self, query: &str) -> bool {
        self.match_case || is_case_sensitive(query)
    }

    /// The query as a regular expression, cased as these options say.
    pub fn pattern(&self, query: &str) -> String {
        let body = if self.regex {
            query.to_string()
        } else {
            regex::escape(query)
        };
        // ASCII word edges: the terminal's search engine cannot take
        // Unicode ones.
        let body = if self.whole_word {
            format!(r"(?-u:\b)(?:{body})(?-u:\b)")
        } else {
            body
        };
        // Said either way, since some engines guess the case from the
        // pattern's letters.
        if self.case_sensitive(query) {
            format!("(?-i){body}")
        } else {
            format!("(?i){body}")
        }
    }
}

/// Whether `c` is part of a word, for matching whole words.
pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A query made ready to match lines of text.
#[derive(Clone, Debug)]
pub struct Matcher {
    regex: regex::Regex,
    whole_word: bool,
    /// Replacements may refer to groups, as `$1`.
    expands: bool,
}

impl Matcher {
    /// `None` for an empty query; an error says what is wrong with a
    /// regular expression that does not compile.
    pub fn new(query: &str, options: FindOptions) -> Result<Option<Self>, String> {
        if query.is_empty() {
            return Ok(None);
        }
        // Whole words are checked after a match, as VS Code does, so a
        // query that starts or ends with punctuation still finds them.
        let pattern = FindOptions {
            whole_word: false,
            ..options
        }
        .pattern(query);
        let regex = regex::RegexBuilder::new(&pattern)
            .multi_line(true)
            .size_limit(8 << 20)
            .build()
            .map_err(|error| match error {
                regex::Error::Syntax(_) => "Invalid regular expression".to_string(),
                _ => "Expression is too big".to_string(),
            })?;
        Ok(Some(Matcher {
            regex,
            whole_word: options.whole_word,
            expands: options.regex,
        }))
    }

    /// Whether a match at `range` of `line` stands as a whole word: no word
    /// goes on past either end of it.
    fn whole(&self, line: &str, range: &Range<usize>) -> bool {
        if !self.whole_word {
            return true;
        }
        let matched = &line[range.clone()];
        let left = line[..range.start].chars().next_back().is_none_or(|c| !is_word_char(c))
            || matched.chars().next().is_some_and(|c| !is_word_char(c));
        let right = line[range.end..].chars().next().is_none_or(|c| !is_word_char(c))
            || matched.chars().next_back().is_some_and(|c| !is_word_char(c));
        left && right
    }

    /// Where the query matches `line`, as byte ranges that never overlap.
    /// Empty matches are passed over.
    pub fn find_in(&self, line: &str) -> Vec<Range<usize>> {
        let mut found = Vec::new();
        let mut at = 0;
        while at <= line.len() {
            let Some(hit) = self.regex.find_at(line, at) else {
                break;
            };
            let range = hit.range();
            if !range.is_empty() && self.whole(line, &range) {
                at = range.end;
                found.push(range);
                if found.len() >= MAX_MATCHES {
                    break;
                }
                continue;
            }
            // Try again a character further on.
            at = range.start
                + line[range.start..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
        }
        found
    }

    /// Adds line-by-line matches in a single piece of selectable text,
    /// keeping byte offsets relative to the entire piece.
    pub fn find_piece(&self, row: usize, piece: usize, text: &str, out: &mut Vec<Range<Place>>) {
        let mut start = 0;
        for line in text.split('\n') {
            if out.len() >= MAX_MATCHES {
                return;
            }
            let place = |offset| Place {
                row,
                piece,
                offset: start + offset,
            };
            for hit in self.find_in(line).into_iter().take(MAX_MATCHES - out.len()) {
                out.push(place(hit.start)..place(hit.end));
            }
            start += line.len() + 1;
        }
    }

    /// Whether the query matches anywhere in `text`.
    pub fn is_match(&self, text: &str) -> bool {
        if !self.whole_word {
            return self.regex.is_match(text);
        }
        text.lines().any(|line| !self.find_in(line).is_empty())
    }

    /// What `matched`, a match of the query, is replaced with: `with` as
    /// it is, or for a regular expression with its groups (`$1`) filled in.
    pub fn replacement(&self, matched: &str, with: &str) -> String {
        if !self.expands {
            return with.to_string();
        }
        match self.regex.captures(matched) {
            Some(groups) => {
                let mut out = String::new();
                groups.expand(&unescape_replacement(with), &mut out);
                out
            }
            None => with.to_string(),
        }
    }
}

/// `\n` and `\t` in a replacement stand for a line break and a tab, as in
/// VS Code.
fn unescape_replacement(with: &str) -> String {
    let mut out = String::with_capacity(with.len());
    let mut chars = with.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// The match to move to from `current` when stepping forward or back
/// through `total` matches, wrapping around at either end.
pub fn step(current: Option<usize>, total: usize, forward: bool) -> Option<usize> {
    if total == 0 {
        return None;
    }
    Some(match (current, forward) {
        (None, true) => 0,
        (None, false) => total - 1,
        (Some(current), true) => (current + 1) % total,
        (Some(current), false) => (current + total - 1) % total,
    })
}

pub enum FindEvent {
    /// The query or how it is matched was changed.
    Changed,
    /// Move to the match below the current one.
    Next,
    /// Move to the match above the current one.
    Previous,
    /// Replace the current match, and move on to the next.
    Replace,
    /// Replace every match.
    ReplaceAll,
    Dismissed,
}

/// The floating find bar. The view that owns it does the searching and
/// reports back what it found.
pub struct FindBar {
    input: Entity<TextInput>,
    replace_input: Entity<TextInput>,
    /// Where the keyboard goes when the bar is dismissed.
    return_focus: FocusHandle,
    /// Enter steps up instead of down: in a terminal the newest output is
    /// at the bottom, so a search works its way back from there.
    enter_steps_up: bool,
    options: FindOptions,
    /// What is wrong with the query, as a regular expression.
    problem: Option<SharedString>,
    /// The owner's text can be changed, so matches can be replaced.
    can_replace: bool,
    /// The row for what to replace matches with is showing.
    replacing: bool,
    /// One-based position of the current match, and how many there are.
    position: Option<usize>,
    total: usize,
}

impl EventEmitter<FindEvent> for FindBar {}

impl FindBar {
    pub fn new(return_focus: FocusHandle, enter_steps_up: bool, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new("Find", cx));
        cx.subscribe(&input, |this, _, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::Changed) {
                this.changed(cx);
            }
        })
        .detach();
        let replace_input = cx.new(|cx| TextInput::new("Replace", cx));
        Self {
            input,
            replace_input,
            return_focus,
            enter_steps_up,
            options: FindOptions::default(),
            problem: None,
            can_replace: false,
            replacing: false,
            position: None,
            total: 0,
        }
    }

    pub fn query(&self, cx: &App) -> String {
        self.input.read(cx).text().to_string()
    }

    pub fn options(&self) -> FindOptions {
        self.options
    }

    /// The query made ready to match text; `None` when there is nothing
    /// to look for, or the regular expression does not compile.
    pub fn matcher(&self, cx: &App) -> Option<Matcher> {
        Matcher::new(&self.query(cx), self.options).ok().flatten()
    }

    /// What matches are replaced with.
    pub fn replacement(&self, cx: &App) -> String {
        self.replace_input.read(cx).text().to_string()
    }

    /// Says whether the owner's text can be changed, which offers Replace.
    pub fn set_can_replace(&mut self, can: bool, cx: &mut Context<Self>) {
        if self.can_replace != can {
            self.can_replace = can;
            self.replacing &= can;
            cx.notify();
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.problem = Matcher::new(&self.query(cx), self.options)
            .err()
            .map(SharedString::from);
        cx.emit(FindEvent::Changed);
        cx.notify();
    }

    fn toggle(&mut self, change: impl FnOnce(&mut FindOptions), cx: &mut Context<Self>) {
        change(&mut self.options);
        self.changed(cx);
    }

    /// Puts the keyboard in the bar with the old query selected, ready to
    /// be typed over.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.input.read(cx).focus_handle(cx);
        window.focus(&handle);
        self.input
            .update(cx, |input, cx| input.select_everything(cx));
    }

    /// Opens the row for replacing, with the keyboard in the query when it
    /// is empty, or else in what to replace it with.
    pub fn focus_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_replace {
            self.focus(window, cx);
            return;
        }
        self.replacing = true;
        let input = if self.query(cx).is_empty() {
            &self.input
        } else {
            &self.replace_input
        };
        let handle = input.read(cx).focus_handle(cx);
        window.focus(&handle);
        input.update(cx, |input, cx| input.select_everything(cx));
        cx.notify();
    }

    /// Puts `text` in as the query, as `⌘F` does with a selection.
    pub fn set_query(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.query(cx) != text {
            self.input.update(cx, |input, cx| input.set_text(text, cx));
        }
    }

    /// Reports the zero-based current match and the number of matches.
    pub fn set_results(&mut self, current: Option<usize>, total: usize, cx: &mut Context<Self>) {
        let position = current.map(|index| index + 1);
        if (self.position, self.total) != (position, total) {
            self.position = position;
            self.total = total;
            cx.notify();
        }
    }

    /// Steps from the keyboard: `onward` is Enter or `⌘G`, otherwise the
    /// shifted key that goes the other way.
    fn step(&mut self, onward: bool, cx: &mut Context<Self>) {
        cx.emit(if onward == self.enter_steps_up {
            FindEvent::Previous
        } else {
            FindEvent::Next
        });
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.return_focus);
        cx.emit(FindEvent::Dismissed);
    }
}

impl Render for FindBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_query = !self.input.read(cx).text().is_empty();
        let total = if self.total >= MAX_MATCHES {
            format!("{MAX_MATCHES}+")
        } else {
            self.total.to_string()
        };
        let (summary, missing) = match (has_query, &self.problem, self.total, self.position) {
            (false, _, _, _) => (String::new(), false),
            (true, Some(problem), _, _) => (problem.to_string(), true),
            (true, None, 0, _) => ("No results".to_string(), true),
            (true, None, _, Some(position)) => (format!("{position} of {total}"), false),
            (true, None, _, None) => (total, false),
        };
        let button = |id: &'static str, glyph: &'static str| {
            div()
                .id(id)
                .size(px(22.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|style| style.bg(theme::bg_active()))
                .child(icon(glyph, px(13.), theme::text_muted()))
        };
        let replacing = self.can_replace && self.replacing;
        let in_replace = self
            .replace_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let options = self.options;
        let text_button = |id: &'static str, label: &'static str, tip: &'static str| {
            div()
                .id(id)
                .h(px(22.))
                .px(px(6.))
                .flex_none()
                .flex()
                .items_center()
                .rounded(px(5.))
                .cursor_pointer()
                .text_size(px(11.5))
                .text_color(theme::text_muted())
                .hover(|style| style.bg(theme::bg_active()))
                .tooltip(move |_, cx| cx.new(|_| TextTip(tip.into())).into())
                .child(label)
        };

        let find_row = div()
            .h(px(30.))
            .flex()
            .items_center()
            .gap(px(4.))
            .when(self.can_replace, |row| {
                row.child(
                    div()
                        .id("find-toggle-replace")
                        .w(px(16.))
                        .h(px(22.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::bg_active()))
                        .tooltip(|_, cx| cx.new(|_| TextTip("Toggle Replace".into())).into())
                        .child(icon(
                            if replacing {
                                "chevron-down"
                            } else {
                                "chevron-right"
                            },
                            px(12.),
                            theme::text_faint(),
                        ))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.replacing = !this.replacing;
                            if this.replacing {
                                this.focus_replace(window, cx);
                            }
                            cx.notify();
                        })),
                )
            })
            .when(!self.can_replace, |row| {
                row.child(icon("search", px(13.), theme::text_faint()))
                    .child(div().w(px(2.)).flex_none())
            })
            .child(self.input.clone())
            .child(
                toggle_button("find-case", "Aa", options.match_case, "Match Case (⌥⌘C)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle(|options| options.match_case ^= true, cx)
                    })),
            )
            .child(
                toggle_button("find-word", "ab", options.whole_word, "Match Whole Word (⌥⌘W)")
                    .underline()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle(|options| options.whole_word ^= true, cx)
                    })),
            )
            .child(
                toggle_button("find-regex", ".*", options.regex, "Use Regular Expression (⌥⌘R)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle(|options| options.regex ^= true, cx)
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .min_w(px(40.))
                    .px(px(4.))
                    .text_size(px(11.5))
                    .text_color(if missing {
                        theme::red()
                    } else {
                        theme::text_faint()
                    })
                    .child(SharedString::from(summary)),
            )
            .child(
                button("find-previous", "chevron-up")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FindEvent::Previous))),
            )
            .child(
                button("find-next", "chevron-down")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FindEvent::Next))),
            )
            .child(
                button("find-close", "close")
                    .on_click(cx.listener(|this, _, window, cx| this.dismiss(window, cx))),
            );

        let replace_row = replacing.then(|| {
            div()
                .h(px(30.))
                .flex()
                .items_center()
                .gap(px(4.))
                .child(div().w(px(16.)).flex_none())
                .child(self.replace_input.clone())
                .child(
                    text_button("find-replace-one", "Replace", "Replace (Enter)")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(FindEvent::Replace))),
                )
                .child(
                    text_button("find-replace-all", "All", "Replace All (⌥⌘Enter)")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(FindEvent::ReplaceAll))),
                )
        });

        div()
            .id("find-bar")
            .key_context("FindBar")
            // Clicks and scrolling stay in the bar instead of reaching the
            // terminal or file underneath.
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            // The input would otherwise keep Enter and Escape to itself.
            .capture_action(cx.listener(move |this, _: &text_input::Submit, _, cx| {
                cx.stop_propagation();
                if in_replace {
                    cx.emit(FindEvent::Replace);
                } else {
                    this.step(true, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &text_input::Cancel, window, cx| {
                cx.stop_propagation();
                this.dismiss(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FindPrevious, _, cx| {
                cx.stop_propagation();
                this.step(false, cx);
            }))
            .on_action(cx.listener(|this, _: &FindNext, _, cx| {
                cx.stop_propagation();
                this.step(true, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleMatchCase, _, cx| {
                this.toggle(|options| options.match_case ^= true, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleWholeWord, _, cx| {
                this.toggle(|options| options.whole_word ^= true, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleRegex, _, cx| {
                this.toggle(|options| options.regex ^= true, cx)
            }))
            .on_action(cx.listener(|this, _: &ReplaceAll, _, cx| {
                if this.can_replace && this.replacing {
                    cx.emit(FindEvent::ReplaceAll);
                }
            }))
            // As wide as it needs, or as the pane it is over allows.
            .w(px(440.))
            .max_w_full()
            .pl(px(7.))
            .pr(px(5.))
            .py(px(1.))
            .flex()
            .flex_col()
            .rounded(px(8.))
            .bg(theme::bg_sidebar())
            .border_1()
            .border_color(theme::border_strong())
            .shadow_lg()
            .font_family(theme::UI_FONT)
            .text_size(theme::ui_text_size())
            .text_color(theme::text())
            .child(find_row)
            .children(replace_row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowercase_queries_ignore_case_and_capitals_make_them_exact() {
        assert!(!is_case_sensitive("error"));
        assert!(is_case_sensitive("Error"));
        let plain = FindOptions::default();
        let line = "Error: error ERROR";
        assert_eq!(found("error", plain, line), vec!["Error", "error", "ERROR"]);
        assert_eq!(found("Error", plain, line), vec!["Error"]);
    }

    #[test]
    fn matches_never_overlap_and_respect_character_boundaries() {
        let plain = FindOptions::default();
        assert_eq!(found("aa", plain, "aaaa"), vec!["aa", "aa"]);
        assert!(found("abc", plain, "ab").is_empty());
        // An ASCII query after text that is not, and one that is not ASCII
        // in another case.
        assert_eq!(found("done", plain, "café → Done"), vec!["Done"]);
        assert_eq!(found("café", plain, "naïve CAFÉ café"), vec!["CAFÉ", "café"]);
        let whole = FindOptions { whole_word: true, ..plain };
        assert_eq!(found("café", whole, "cafés café"), vec!["café"]);
    }

    fn found(query: &str, options: FindOptions, line: &str) -> Vec<String> {
        Matcher::new(query, options)
            .unwrap()
            .unwrap()
            .find_in(line)
            .into_iter()
            .map(|range| line[range].to_string())
            .collect()
    }

    #[test]
    fn the_three_toggles_change_what_matches() {
        let plain = FindOptions::default();
        let line = "let Cursor = cursor(); recursor";
        assert_eq!(found("cursor", plain, line), vec!["Cursor", "cursor", "cursor"]);
        // A capital still makes it exact with Match Case off.
        assert_eq!(found("Cursor", plain, line), vec!["Cursor"]);
        let case = FindOptions { match_case: true, ..plain };
        assert_eq!(found("cursor", case, line), vec!["cursor", "cursor"]);
        let word = FindOptions { whole_word: true, ..plain };
        assert_eq!(found("cursor", word, line), vec!["Cursor", "cursor"]);
        // Punctuation at the ends of the query needs no word around it.
        assert_eq!(found("= cursor", word, line), vec!["= cursor"]);
        let regex = FindOptions { regex: true, ..plain };
        assert_eq!(found(r"c\w+r\(", regex, line), vec!["cursor("]);
        // Plain text is plain, however it looks.
        assert_eq!(found("r()", plain, "a.r() b"), vec!["r()"]);
        assert!(found(".", plain, "abc").is_empty());
        // A regex that matches nothing wide moves on rather than stopping.
        assert_eq!(found("x*", regex, "axxb x"), vec!["xx", "x"]);
    }

    #[test]
    fn empty_and_broken_queries_say_so() {
        let regex = FindOptions { regex: true, ..FindOptions::default() };
        assert!(Matcher::new("", regex).unwrap().is_none());
        assert!(Matcher::new("(unclosed", regex).is_err());
        assert!(Matcher::new("(unclosed", FindOptions::default()).unwrap().is_some());
    }

    #[test]
    fn replacements_fill_in_groups_only_for_regular_expressions() {
        let regex = FindOptions { regex: true, ..FindOptions::default() };
        let matcher = Matcher::new(r"(\w+)=(\d+)", regex).unwrap().unwrap();
        assert_eq!(matcher.replacement("width=40", "$2:$1"), "40:width");
        assert_eq!(matcher.replacement("width=40", r"$1\n"), "width\n");
        let plain = Matcher::new("a=1", FindOptions::default()).unwrap().unwrap();
        assert_eq!(plain.replacement("a=1", "$1"), "$1");
    }

    #[test]
    fn each_piece_marks_its_own_matches_and_the_current_one_stands_out() {
        let at = |row, piece, start, end| {
            let place = |offset| Place { row, piece, offset };
            place(start)..place(end)
        };
        let matches = [
            at(0, 0, 0, 2),
            at(1, 0, 1, 3),
            at(1, 0, 5, 7),
            at(1, 2, 0, 2),
            at(1, 2, 9, 30),
        ];
        let found = Found {
            matches: &matches,
            current: Some(2),
            scroll: None,
        };
        assert_eq!(
            found.highlights(0, 0, "ab"),
            vec![(0..2, match_style(false))]
        );
        assert_eq!(
            found.highlights(1, 0, "xabxxab"),
            vec![(1..3, match_style(false)), (5..7, match_style(true))]
        );
        assert!(found.highlights(1, 1, "anything").is_empty());
        // A match past the end of text that has since changed is left out.
        assert_eq!(
            found.highlights(1, 2, "ab"),
            vec![(0..2, match_style(false))]
        );
        let scroll = ScrollHandle::new();
        let found = Found {
            scroll: Some((&scroll, 1, 2)),
            ..found
        };
        assert!(found.scroll_for(1, 2).is_some());
        assert!(found.scroll_for(1, 0).is_none());
        assert!(Found::default().scroll_for(0, 0).is_none());
    }

    #[test]
    fn stepping_wraps_around_both_ends() {
        assert_eq!(step(None, 0, true), None);
        assert_eq!(step(None, 3, true), Some(0));
        assert_eq!(step(None, 3, false), Some(2));
        assert_eq!(step(Some(2), 3, true), Some(0));
        assert_eq!(step(Some(0), 3, false), Some(2));
        assert_eq!(step(Some(1), 3, true), Some(2));
    }
}
