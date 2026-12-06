//! The panel `⌘I` opens over a workspace: every terminal and chat tab, in
//! sidebar order, with what each chat is about and where it was left.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    div, prelude::*, px, relative, AnyElement, App, Context, EntityId, EventEmitter, FocusHandle,
    Focusable, FontWeight, KeyDownEvent, MouseButton, ScrollHandle, Subscription,
    Task, Window,
};

use crate::assets::icon;
use crate::codex_exec::MODEL_NAME;
use crate::home::display_path;
use crate::pane::{status_color, terminal_glyph};
use crate::sessions::{self, Agent, Session};
use crate::tab_summary::{Job, Summaries, Summary};
use crate::terminal::Status;
use crate::theme;

/// The shortcut that opens and closes the panel, as the hint spells it.
const SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⌘I"
} else {
    "Ctrl+Shift+I"
};

/// One tab, as the panel lists it.
pub struct TabEntry {
    pub item: EntityId,
    pub agent: Option<Agent>,
    pub title: String,
    pub cwd: PathBuf,
    /// What a plain terminal is running.
    pub process: String,
    pub status: Status,
    /// The chat the tab shows or runs, once it is known and on disk.
    pub chat: Option<Session>,
    /// The tab being looked at when the panel opened.
    pub current: bool,
}

pub enum SummaryPanelEvent {
    /// Go to this tab.
    Show(EntityId),
    /// Closed from the panel: focus goes back where it was.
    Dismissed,
    /// Focus moved elsewhere, which closes the panel and leaves focus there.
    Left,
}

pub struct SummaryPanel {
    focus_handle: FocusHandle,
    entries: Vec<TabEntry>,
    highlighted: usize,
    scroll: ScrollHandle,
    /// Chats summaries were asked for while the panel has been open, so each
    /// is asked for once per opening.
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
    pub fn new(entries: Vec<TabEntry>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        cx.default_global::<Summaries>();
        let subscriptions = vec![
            cx.observe_global::<Summaries>(|_, cx| cx.notify()),
            cx.on_focus_out(&focus_handle, window, |_, _, window, cx| {
                // Another app being brought forward takes focus from every
                // window; the panel is still there on coming back.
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
            scroll: ScrollHandle::new(),
            requested: HashSet::new(),
            _tick: tick,
            _subscriptions: subscriptions,
        };
        panel.set_entries(entries, cx);
        panel.scroll.scroll_to_item(panel.highlighted);
        panel
    }

    /// Brings the list up to date with the window's tabs, keeping the same
    /// tab highlighted, and asks for summaries of chats newly found.
    pub fn set_entries(&mut self, entries: Vec<TabEntry>, cx: &mut Context<Self>) {
        let highlighted = self.entries.get(self.highlighted).map(|entry| entry.item);
        self.entries = entries;
        if let Some(item) = highlighted {
            self.highlighted = self
                .entries
                .iter()
                .position(|entry| entry.item == item)
                .unwrap_or(self.highlighted);
        }
        self.highlighted = self.highlighted.min(self.entries.len().saturating_sub(1));
        for chat in self.entries.iter().filter_map(|entry| entry.chat.as_ref()) {
            if self.requested.insert(chat.id.clone()) {
                Summaries::request(chat, cx);
            }
        }
        cx.notify();
    }

    fn move_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.entries.is_empty() {
            return;
        }
        let last = self.entries.len() as isize - 1;
        self.highlighted = (self.highlighted as isize + delta).clamp(0, last) as usize;
        self.scroll.scroll_to_item(self.highlighted);
        cx.notify();
    }

    fn show(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(entry) = self.entries.get(index) {
            cx.emit(SummaryPanelEvent::Show(entry.item));
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.modified() {
            return;
        }
        match keystroke.key.as_str() {
            "up" => self.move_highlight(-1, cx),
            "down" => self.move_highlight(1, cx),
            "pageup" => self.move_highlight(-5, cx),
            "pagedown" => self.move_highlight(5, cx),
            "home" => self.move_highlight(isize::MIN / 2, cx),
            "end" => self.move_highlight(isize::MAX / 2, cx),
            "enter" => self.show(self.highlighted, cx),
            "escape" => cx.emit(SummaryPanelEvent::Dismissed),
            key => match key.parse::<usize>() {
                Ok(number @ 1..=9) => self.show(number - 1, cx),
                _ => return,
            },
        }
        cx.stop_propagation();
    }

    // ---- drawing ------------------------------------------------------------

    fn render_header(&self) -> impl IntoElement + use<> {
        let chats = self.entries.iter().filter(|entry| entry.chat.is_some()).count();
        let count = match (self.entries.len(), chats) {
            (1, _) => "1 tab".to_string(),
            (tabs, 0) => format!("{tabs} tabs"),
            (tabs, 1) => format!("{tabs} tabs, 1 chat"),
            (tabs, chats) => format!("{tabs} tabs, {chats} chats"),
        };
        div()
            .flex_none()
            .h(px(40.))
            .px(px(14.))
            .flex()
            .items_center()
            .gap(px(8.))
            .border_b_1()
            .border_color(theme::border())
            .child(icon("sparkle", px(13.), theme::accent()))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child("What each tab is about"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(theme::text_faint())
                    .child(count),
            )
            .child(key_hint(SHORTCUT))
    }

    fn render_footer(&self) -> impl IntoElement + use<> {
        div()
            .flex_none()
            .h(px(30.))
            .px(px(14.))
            .flex()
            .items_center()
            .gap(px(12.))
            .border_t_1()
            .border_color(theme::border())
            .text_size(px(11.))
            .text_color(theme::text_faint())
            .child(hint("↑↓", "move"))
            .child(hint("Return", "go to the tab"))
            .child(hint("1–9", "jump"))
            .child(hint("Esc", "close"))
            .child(div().flex_1())
            .child(format!("Summaries by {MODEL_NAME}"))
    }

    fn render_entry(
        &self,
        index: usize,
        standing: Standing,
        now: u64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entry = &self.entries[index];
        let highlighted = index == self.highlighted;
        let (glyph, tint) = terminal_glyph(entry.agent);
        let folder = entry
            .cwd
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| display_path(&entry.cwd));
        let place = match &entry.chat {
            Some(chat) => match sessions::format_age(chat.modified, now).as_str() {
                "now" => format!("{folder} · active now"),
                age => format!("{folder} · {age} ago"),
            },
            None => folder,
        };
        let Standing { made, job } = standing;
        let updating = made.is_some() && matches!(job, Some(JobState::Running(_)));

        let header = div()
            .flex()
            .items_center()
            .gap(px(7.))
            .child(
                div()
                    .flex_none()
                    .w(px(14.))
                    .text_size(px(11.))
                    .text_color(theme::text_faint())
                    .child(if index < 9 {
                        format!("{}", index + 1)
                    } else {
                        String::new()
                    }),
            )
            .child(icon(glyph, px(13.), tint))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(if highlighted {
                        theme::text()
                    } else {
                        theme::text_muted()
                    })
                    .child(entry.title.clone()),
            )
            .when_some(status_color(entry.status), |row, color| {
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
            })
            .child(
                div()
                    .flex_none()
                    .max_w(px(220.))
                    .truncate()
                    .text_size(px(11.))
                    .text_color(theme::text_faint())
                    .child(place),
            );

        let faint = |text: String| {
            div()
                .text_size(px(12.))
                .text_color(theme::text_faint())
                .child(text)
                .into_any_element()
        };
        let mut body: Vec<AnyElement> = Vec::new();
        if let Some(summary) = &made {
            body.push(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(summary.topic.clone())
                    .into_any_element(),
            );
            if !summary.summary.is_empty() {
                body.push(
                    div()
                        .text_color(theme::text_muted())
                        .child(summary.summary.clone())
                        .into_any_element(),
                );
            }
            if !summary.status.is_empty() {
                body.push(
                    div()
                        .flex()
                        .gap(px(6.))
                        .text_color(theme::text_muted())
                        .child(div().flex_none().text_color(theme::accent()).child("Left off"))
                        .child(div().flex_1().min_w_0().child(summary.status.clone()))
                        .into_any_element(),
                );
            }
        }
        match (&entry.chat, job) {
            (None, _) => body.push(faint(match entry.agent {
                Some(_) => "No chat to summarize yet.".to_string(),
                None if entry.process.is_empty() => {
                    format!("A terminal in {}.", display_path(&entry.cwd))
                }
                None => format!(
                    "A terminal in {}, running {}.",
                    display_path(&entry.cwd),
                    entry.process
                ),
            })),
            (Some(_), Some(JobState::Running(secs))) if made.is_none() => body.push(faint(
                format!("{MODEL_NAME} is reading the chat… {secs}s"),
            )),
            (Some(_), Some(JobState::Empty)) if made.is_none() => {
                body.push(faint("Nothing in this chat yet.".into()))
            }
            (Some(_), Some(JobState::Failed(message))) => body.push(
                div()
                    .text_size(px(12.))
                    .text_color(theme::red())
                    .child(message)
                    .into_any_element(),
            ),
            _ => {}
        }

        div()
            .id(("tab-summary", index))
            .flex_none()
            .px(px(14.))
            .py(px(9.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .border_b_1()
            .border_color(theme::border())
            .cursor_pointer()
            .when(highlighted, |card| card.bg(theme::bg_active()))
            .when(!highlighted, |card| card.hover(|style| style.bg(theme::bg_hover())))
            .child(header)
            .child(div().pl(px(21.)).flex().flex_col().gap(px(3.)).children(body))
            .on_click(cx.listener(move |this, _, _, cx| this.show(index, cx)))
            .into_any_element()
    }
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
        .flex()
        .items_center()
        .gap(px(5.))
        .child(key_hint(key))
        .child(action)
}

impl Render for SummaryPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = sessions::now_secs();
        // Read without `default_global`, which would tell observers (this
        // panel among them) that the summaries changed, and draw again.
        let standings: Vec<Standing> = self
            .entries
            .iter()
            .map(|entry| Standing::of(entry.chat.as_ref(), cx.try_global::<Summaries>()))
            .collect();
        let cards: Vec<AnyElement> = standings
            .into_iter()
            .enumerate()
            .map(|(index, standing)| self.render_entry(index, standing, now, cx))
            .collect();
        let empty = cards.is_empty();

        div()
            .id("summary-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(48.))
            .pb(px(24.))
            .bg(gpui::hsla(0., 0., 0., 0.35))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.emit(SummaryPanelEvent::Dismissed)),
            )
            .child(
                div()
                    .id("summary-panel")
                    .key_context("SummaryPanel")
                    .track_focus(&self.focus_handle)
                    .on_key_down(cx.listener(Self::key_down))
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .w(px(680.))
                    .max_w(relative(0.92))
                    .max_h_full()
                    .flex()
                    .flex_col()
                    .bg(theme::bg_sidebar())
                    .border_1()
                    .border_color(theme::border_strong())
                    .rounded(px(10.))
                    .shadow_lg()
                    .overflow_hidden()
                    .text_color(theme::text())
                    .child(self.render_header())
                    .child(
                        div()
                            .id("summary-list")
                            .flex_initial()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .when(empty, |list| {
                                list.child(
                                    div()
                                        .p(px(14.))
                                        .text_color(theme::text_faint())
                                        .child("No terminals or chats open in this window."),
                                )
                            })
                            .children(cards),
                    )
                    .child(self.render_footer()),
            )
    }
}
