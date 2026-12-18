//! What each tab is about, shown on the panes themselves while `⌘I` has it
//! open: every pane gets a card over its body saying what the tab it shows
//! is about and where it was left, and a bar of keys sits at the bottom of
//! the window. A pane's other tabs can be flipped through in place.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    div, prelude::*, relative, AnyElement, App, Context, Entity, EntityId, EventEmitter,
    FocusHandle, Focusable, FontWeight, KeyDownEvent, MouseButton, Subscription, Task,
    WeakEntity, Window,
};

use crate::assets::icon;
use crate::codex_exec::MODEL_NAME;
use crate::home::display_path;
use crate::pane::{status_color, terminal_glyph};
use crate::scale::px;
use crate::sessions::{self, Agent, Session};
use crate::tab_summary::{Job, Summaries, Summary};
use crate::terminal::Status;
use crate::theme;
use crate::workspace::{NextPane, NextTab, PrevPane, PrevTab};

/// The widest the text on a card runs, however wide its pane.
const CARD_TEXT_WIDTH: f32 = 720.;

/// The tab a pane shows, as its card describes it.
pub struct TabEntry {
    pub agent: Option<Agent>,
    pub title: String,
    pub cwd: PathBuf,
    /// What a plain terminal is running.
    pub process: String,
    pub status: Status,
    /// The chat the tab shows or runs, once it is known and on disk.
    pub chat: Option<Session>,
    /// The file the tab shows, when it is a file rather than a terminal or
    /// a chat.
    pub file: Option<PathBuf>,
}

/// One pane, as the card over it describes it.
pub struct PaneEntry {
    pub pane: EntityId,
    /// The tab the pane shows, unless it has none.
    pub shown: Option<TabEntry>,
    /// Which of the pane's tabs is showing (zero-based), and how many it has.
    pub position: usize,
    pub tabs: usize,
    /// The chats in the pane's other tabs, summarized ahead of being
    /// flipped to.
    pub hidden_chats: Vec<Session>,
    /// The pane being worked in when the summaries were opened.
    pub current: bool,
}

pub enum SummaryPanelEvent {
    /// Go to this pane, closing the summaries.
    Show(EntityId),
    /// Show the tab `delta` places along in this pane, leaving the
    /// summaries open.
    Flip { pane: EntityId, delta: isize },
    /// Closed from the summaries: focus goes back where it was.
    Dismissed,
    /// Focus moved elsewhere, which closes the summaries and leaves focus
    /// there.
    Left,
}

pub struct SummaryPanel {
    focus_handle: FocusHandle,
    entries: Vec<PaneEntry>,
    /// The pane whose card Return goes to and `[` `]` flip.
    highlighted: usize,
    /// Chats summaries were asked for while the summaries have been open,
    /// so each is asked for once per opening.
    requested: HashSet<String>,
    /// Keeps the time spent on a summary moving.
    _tick: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SummaryPanelEvent> for SummaryPanel {}

impl Focusable for SummaryPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SummaryPanel {
    pub fn new(entries: Vec<PaneEntry>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        cx.default_global::<Summaries>();
        let subscriptions = vec![
            cx.observe_global::<Summaries>(|_, cx| cx.notify()),
            cx.on_focus_out(&focus_handle, window, |_, _, window, cx| {
                // Another app being brought forward takes focus from every
                // window; the summaries are still there on coming back.
                if window.is_window_active() {
                    cx.emit(SummaryPanelEvent::Left);
                }
            }),
        ];
        let tick = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                break;
            }
        });
        let highlighted = entries.iter().position(|entry| entry.current).unwrap_or(0);
        let mut panel = Self {
            focus_handle,
            entries: Vec::new(),
            highlighted,
            requested: HashSet::new(),
            _tick: tick,
            _subscriptions: subscriptions,
        };
        panel.set_entries(entries, cx);
        panel
    }

    /// Brings the cards up to date with the window's panes, keeping the
    /// same pane highlighted, and asks for summaries of chats newly found:
    /// the ones showing first, then those in tabs behind them.
    pub fn set_entries(&mut self, entries: Vec<PaneEntry>, cx: &mut Context<Self>) {
        let highlighted = self.entries.get(self.highlighted).map(|entry| entry.pane);
        self.entries = entries;
        if let Some(pane) = highlighted {
            self.highlighted = self
                .entries
                .iter()
                .position(|entry| entry.pane == pane)
                .unwrap_or(self.highlighted);
        }
        self.highlighted = self.highlighted.min(self.entries.len().saturating_sub(1));
        let showing = self
            .entries
            .iter()
            .filter_map(|entry| entry.shown.as_ref()?.chat.as_ref());
        let behind = self.entries.iter().flat_map(|entry| &entry.hidden_chats);
        for chat in showing.chain(behind) {
            if self.requested.insert(chat.id.clone()) {
                Summaries::request(chat, cx);
            }
        }
        cx.notify();
    }

    /// Moves the highlight `delta` panes along, going round at the ends.
    fn move_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.entries.is_empty() {
            return;
        }
        let count = self.entries.len() as isize;
        self.highlighted = (self.highlighted as isize + delta).rem_euclid(count) as usize;
        cx.notify();
    }

    fn show(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(entry) = self.entries.get(index) {
            cx.emit(SummaryPanelEvent::Show(entry.pane));
        }
    }

    /// Flips the pane at `index` to the tab `delta` places along, and
    /// highlights it.
    fn flip(&mut self, index: usize, delta: isize, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get(index) else {
            return;
        };
        if entry.tabs > 1 {
            let pane = entry.pane;
            self.highlighted = index;
            cx.emit(SummaryPanelEvent::Flip { pane, delta });
            cx.notify();
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        // Shortcuts with these go on to the window, ⌘I among them.
        if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
            return;
        }
        match (keystroke.key.as_str(), modifiers.shift) {
            ("tab", true) => self.move_highlight(-1, cx),
            (_, true) => return,
            ("tab" | "right" | "down", _) => self.move_highlight(1, cx),
            ("left" | "up", _) => self.move_highlight(-1, cx),
            ("[", _) => self.flip(self.highlighted, -1, cx),
            ("]", _) => self.flip(self.highlighted, 1, cx),
            ("enter", _) => self.show(self.highlighted, cx),
            ("escape", _) => cx.emit(SummaryPanelEvent::Dismissed),
            (key, _) => match key.parse::<usize>() {
                Ok(number @ 1..=9) => self.show(number - 1, cx),
                _ => return,
            },
        }
        cx.stop_propagation();
    }

    /// What goes over `pane` while the summaries are open: its body dimmed,
    /// under a card saying what the tab it shows is about. Clicking it goes
    /// to the pane. `None` for a pane the summaries don't know of.
    pub fn overlay(panel: &Entity<Self>, pane: EntityId, cx: &App) -> Option<AnyElement> {
        let this = panel.read(cx);
        let index = this.entries.iter().position(|entry| entry.pane == pane)?;
        let entry = &this.entries[index];
        let chat = entry.shown.as_ref().and_then(|tab| tab.chat.as_ref());
        // Read without `default_global`, which would tell observers (the
        // panel among them) that the summaries changed, and draw again.
        let standing = Standing::of(chat, cx.try_global::<Summaries>());
        let card = this.render_card(index, standing, sessions::now_secs(), panel.downgrade());
        let weak = panel.downgrade();
        Some(
            div()
                .id(("pane-summary", index))
                .absolute()
                .top(theme::tab_height())
                .left_0()
                .right_0()
                .bottom_0()
                .occlude()
                .p(px(10.))
                // Solid, as the card leaves only a rim of the pane showing.
                .bg(theme::bg_app())
                .cursor_pointer()
                // Focus stays with the summaries until the click lands.
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.show(index, cx));
                })
                .child(card)
                .into_any_element(),
        )
    }

    // ---- drawing ------------------------------------------------------------

    fn render_card(
        &self,
        index: usize,
        standing: Standing,
        now: u64,
        this: WeakEntity<Self>,
    ) -> AnyElement {
        let entry = &self.entries[index];
        let highlighted = index == self.highlighted;
        let number = div()
            .flex_none()
            .min_w(px(18.))
            .flex()
            .justify_center()
            .px(px(4.))
            .py(px(1.))
            .rounded(px(4.))
            .border_1()
            .border_color(if highlighted {
                theme::accent()
            } else {
                theme::border_strong()
            })
            .text_size(px(10.5))
            .text_color(if highlighted {
                theme::text()
            } else {
                theme::text_muted()
            })
            .child(if index < 9 {
                format!("{}", index + 1)
            } else {
                "·".to_string()
            });

        let mut header = div().flex().items_center().gap(px(8.)).child(number);
        let mut body: Vec<AnyElement> = Vec::new();
        match &entry.shown {
            None => body.push(faint("Nothing open in this pane.".into())),
            Some(tab) => {
                let (glyph, tint) = match tab.file {
                    Some(_) => ("file", theme::text_muted()),
                    None => terminal_glyph(tab.agent),
                };
                let Standing { made, job } = standing;
                let updating = made.is_some() && matches!(job, Some(JobState::Running(_)));
                header = header
                    .child(icon(glyph, px(14.), tint))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(tab.title.clone()),
                    )
                    .when_some(status_color(tab.status), |row, color| {
                        row.child(div().flex_none().size(px(7.)).rounded_full().bg(color))
                    })
                    .when(updating, |row| {
                        row.child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(theme::text_faint())
                                .child("updating…"),
                        )
                    });
                // The flipper sits here rather than by the title, which
                // needs the room more in a narrow pane.
                body.push(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(theme::text_faint())
                                .child(place(tab, now)),
                        )
                        .when(entry.tabs > 1, |row| {
                            row.child(flipper(index, entry, highlighted, this))
                        })
                        .into_any_element(),
                );
                body.extend(describe(tab, made, job));
            }
        }

        // The card takes the whole pane, so every pane reads alike whatever
        // its shape; the text keeps to a column it can be read in, in the
        // middle. Text taller than the pane scrolls, from its top.
        let content = div()
            .flex_none()
            .w_full()
            .max_w(px(CARD_TEXT_WIDTH))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(header)
            .children(body);
        div()
            .id(("pane-summary-card", index))
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .bg(theme::bg_sidebar())
            .border_1()
            .border_color(if highlighted {
                theme::accent()
            } else {
                theme::border_strong()
            })
            .rounded(px(10.))
            .shadow_lg()
            .text_color(theme::text())
            .child(
                div()
                    .flex_none()
                    .min_h_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .px(px(22.))
                    .py(px(20.))
                    .child(content),
            )
            .into_any_element()
    }
}

/// Where a tab is and how lately its chat moved, for under its title.
fn place(tab: &TabEntry, now: u64) -> String {
    if let Some(file) = &tab.file {
        return display_path(file);
    }
    let folder = tab
        .cwd
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| display_path(&tab.cwd));
    match &tab.chat {
        Some(chat) => match sessions::format_age(chat.modified, now).as_str() {
            "now" => format!("{folder} · active now"),
            age => format!("{folder} · {age} ago"),
        },
        None => folder,
    }
}

/// What a tab is about: its chat's summary and where the chat was left,
/// how the summary is coming along, or for a terminal or file, what it is.
fn describe(tab: &TabEntry, made: Option<Summary>, job: Option<JobState>) -> Vec<AnyElement> {
    let mut body: Vec<AnyElement> = Vec::new();
    if let Some(summary) = &made {
        body.push(
            div()
                .pt(px(6.))
                .text_size(px(20.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(summary.topic.clone())
                .into_any_element(),
        );
        if !summary.summary.is_empty() {
            body.push(
                div()
                    .text_size(px(14.))
                    .text_color(theme::text_muted())
                    .child(summary.summary.clone())
                    .into_any_element(),
            );
        }
        if !summary.status.is_empty() {
            body.push(
                div()
                    .flex()
                    .gap(px(8.))
                    .text_size(px(14.))
                    .text_color(theme::text_muted())
                    .child(div().flex_none().text_color(theme::accent()).child("Left off"))
                    .child(div().flex_1().min_w_0().child(summary.status.clone()))
                    .into_any_element(),
            );
        }
    }
    match (&tab.chat, job) {
        (None, _) => body.push(faint(match (&tab.file, tab.agent) {
            (Some(_), _) => "A file.".to_string(),
            (None, Some(_)) => "No chat to summarize yet.".to_string(),
            (None, None) if tab.process.is_empty() => {
                format!("A terminal in {}.", display_path(&tab.cwd))
            }
            (None, None) => format!(
                "A terminal in {}, running {}.",
                display_path(&tab.cwd),
                tab.process
            ),
        })),
        (Some(_), Some(JobState::Running(secs))) if made.is_none() => {
            body.push(faint(format!("{MODEL_NAME} is reading the chat… {secs}s")))
        }
        (Some(_), Some(JobState::Empty)) if made.is_none() => {
            body.push(faint("Nothing in this chat yet.".into()))
        }
        (Some(_), Some(JobState::Failed(message))) => body.push(
            div()
                .text_size(px(13.))
                .text_color(theme::red())
                .child(message)
                .into_any_element(),
        ),
        _ => {}
    }
    body
}

fn faint(text: String) -> AnyElement {
    div()
        .text_size(px(13.))
        .text_color(theme::text_faint())
        .child(text)
        .into_any_element()
}

/// The arrows for flipping a pane through its tabs, around which of them
/// is showing.
fn flipper(
    index: usize,
    entry: &PaneEntry,
    highlighted: bool,
    this: WeakEntity<SummaryPanel>,
) -> impl IntoElement {
    let arrow = |id: &'static str, glyph: &'static str, delta: isize| {
        let this = this.clone();
        div()
            .id((id, index))
            .flex_none()
            .p(px(3.))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(|style| style.bg(theme::bg_hover()))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let _ = this.update(cx, |this, cx| this.flip(index, delta, cx));
            })
            .child(icon(glyph, px(12.), theme::text_muted()))
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(2.))
        .text_size(px(11.))
        .text_color(theme::text_faint())
        .child(arrow("pane-summary-back", "chevron-left", -1))
        .child(format!("{} of {}", entry.position + 1, entry.tabs))
        .child(arrow("pane-summary-on", "chevron-right", 1))
        .when(highlighted, |row| row.child(key_hint("[ ]")))
}

/// Where a tab's summary stands, read out of `Summaries` for drawing.
struct Standing {
    made: Option<Summary>,
    job: Option<JobState>,
}

enum JobState {
    /// Being made, for this many seconds.
    Running(u64),
    Empty,
    Failed(String),
}

impl Standing {
    fn of(chat: Option<&Session>, summaries: Option<&Summaries>) -> Self {
        let (Some(chat), Some(summaries)) = (chat, summaries) else {
            return Self { made: None, job: None };
        };
        let job = summaries.job(&chat.id).map(|job| match job {
            Job::Running { started, .. } => JobState::Running(started.elapsed().as_secs()),
            Job::Empty => JobState::Empty,
            Job::Failed(message) => JobState::Failed(message.clone()),
        });
        Self {
            made: summaries.made(&chat.id).cloned(),
            job,
        }
    }
}

/// A key, drawn as a key cap.
fn key_hint(key: &'static str) -> impl IntoElement {
    div()
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .rounded(px(4.))
        .border_1()
        .border_color(theme::border_strong())
        .text_size(px(10.5))
        .text_color(theme::text_muted())
        .child(key)
}

/// A key and what it does.
fn hint(key: &'static str, action: &'static str) -> impl IntoElement {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(5.))
        .child(key_hint(key))
        .child(action)
}

impl Render for SummaryPanel {
    /// The bar of keys along the bottom of the window. It holds focus while
    /// the summaries are open, so the keys come here; the cards themselves
    /// are drawn over the panes, through `overlay`.
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(16.))
            .flex()
            .justify_center()
            .child(
                div()
                    .id("summary-keys")
                    .key_context("SummaryPanel")
                    .track_focus(&self.focus_handle)
                    .on_key_down(cx.listener(Self::key_down))
                    .on_action(cx.listener(|this, _: &NextTab, _, cx| {
                        this.flip(this.highlighted, 1, cx)
                    }))
                    .on_action(cx.listener(|this, _: &PrevTab, _, cx| {
                        this.flip(this.highlighted, -1, cx)
                    }))
                    .on_action(cx.listener(|this, _: &NextPane, _, cx| this.move_highlight(1, cx)))
                    .on_action(cx.listener(|this, _: &PrevPane, _, cx| {
                        this.move_highlight(-1, cx)
                    }))
                    .occlude()
                    .max_w(relative(0.92))
                    .h(px(34.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .overflow_hidden()
                    .bg(theme::bg_sidebar())
                    .border_1()
                    .border_color(theme::border_strong())
                    .rounded(px(8.))
                    .shadow_lg()
                    .text_size(px(11.))
                    .text_color(theme::text_faint())
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(icon("sparkle", px(12.), theme::accent()))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child("What each tab is about"),
                            ),
                    )
                    .child(hint("←→", "pane"))
                    .child(hint("[ ]", "other tabs"))
                    .child(hint("Return", "go"))
                    .child(hint("Esc", "close"))
                    .child(
                        div()
                            .flex_none()
                            .truncate()
                            .child(format!("Summaries by {MODEL_NAME}")),
                    )
                    // A file drawn as a page would show through the bar.
                    .child(crate::web_view::cover()),
            )
    }
}
