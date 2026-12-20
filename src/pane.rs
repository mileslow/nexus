//! A pane: a strip of tabs over one visible terminal or file. The file
//! viewer is a pane too, one that holds only files.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    canvas, div, prelude::*, AnyElement, App, Bounds, ClickEvent, Context,
    DragMoveEvent, EmptyView, Entity, EntityId, EventEmitter, FocusHandle, Focusable,
    MouseButton, MouseDownEvent, Pixels, Point, Rgba, SharedString, Subscription, Task,
    WeakEntity, Window,
};

use crate::agent::view::TextTip;
use crate::agent::{AgentEvent, AgentView};
use crate::assets::icon;
use crate::file_view::FileView;
use crate::layout::Direction;
use crate::links::{LinkTarget, MenuLink};
use crate::scale::{self, px};
use crate::sessions::Agent;
use crate::terminal::{Status, TerminalEvent, TerminalView};
use crate::theme;

/// A zero-based position in the focused pane's tab strip.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = nexus, no_json)]
pub struct SelectTab(usize);

pub fn numbered_tabs() -> impl Iterator<Item = (usize, SelectTab)> {
    (1..=9).map(|number| (number, SelectTab(number - 1)))
}

pub fn tab_bindings() -> impl Iterator<Item = gpui::KeyBinding> {
    numbered_tabs().map(|(number, action)| {
        gpui::KeyBinding::new(&format!("ctrl-{number}"), action, Some("MultiTabPane"))
    })
}

#[derive(Clone)]
pub enum PaneItem {
    Terminal(Entity<TerminalView>),
    File(Entity<FileView>),
    /// A Claude Code or Codex chat shown as a page.
    Agent(Entity<AgentView>),
}

impl PaneItem {
    pub fn entity_id(&self) -> EntityId {
        match self {
            PaneItem::Terminal(terminal) => terminal.entity_id(),
            PaneItem::File(file) => file.entity_id(),
            PaneItem::Agent(agent) => agent.entity_id(),
        }
    }

    pub fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            PaneItem::Terminal(terminal) => terminal.focus_handle(cx),
            PaneItem::File(file) => file.focus_handle(cx),
            PaneItem::Agent(agent) => agent.focus_handle(cx),
        }
    }

    pub fn title(&self, cx: &App) -> SharedString {
        match self {
            PaneItem::Terminal(terminal) => terminal.read(cx).title().into(),
            PaneItem::File(file) => file.read(cx).title(),
            PaneItem::Agent(agent) => agent.read(cx).title().into(),
        }
    }

    /// How much larger than normal the tab draws its text, or `None` for a
    /// tab that cannot be zoomed (a chat shown as a page).
    pub fn zoom(&self, cx: &App) -> Option<f32> {
        match self {
            PaneItem::Terminal(terminal) => Some(terminal.read(cx).zoom()),
            PaneItem::File(file) => Some(file.read(cx).zoom()),
            PaneItem::Agent(_) => None,
        }
    }

    pub fn set_zoom(&self, zoom: f32, cx: &mut App) {
        let zoom = clamp_zoom(zoom);
        match self {
            PaneItem::Terminal(terminal) => terminal.update(cx, |view, cx| view.set_zoom(zoom, cx)),
            PaneItem::File(file) => file.update(cx, |view, cx| view.set_zoom(zoom, cx)),
            PaneItem::Agent(_) => {}
        }
    }

    pub fn as_terminal(&self) -> Option<&Entity<TerminalView>> {
        match self {
            PaneItem::Terminal(terminal) => Some(terminal),
            PaneItem::File(_) | PaneItem::Agent(_) => None,
        }
    }

    pub fn as_agent(&self) -> Option<&Entity<AgentView>> {
        match self {
            PaneItem::Agent(agent) => Some(agent),
            PaneItem::Terminal(_) | PaneItem::File(_) => None,
        }
    }
}

pub enum PaneEvent {
    /// Keyboard focus moved into this pane.
    Focused,
    /// The last tab closed.
    Emptied,
    /// Tab `item` was closed by hand, from place `index`, with the width
    /// its tab had been dragged to. It is handed on still running, so
    /// `⌘Z` can put it back.
    Closed {
        item: PaneItem,
        index: usize,
        width: Option<Pixels>,
    },
    /// Tabs or their titles changed.
    Changed,
    /// A link was Cmd-clicked in one of this pane's terminals.
    Open(LinkTarget),
    Split(Direction),
    NewTerminal,
    /// A chat in this pane picked a model of the other agent after it had
    /// begun: start a new chat on that model beside it.
    NewChat { agent: Agent, model: String },
    /// `/new` was typed in chat `item`: a new chat on the same model takes
    /// its place.
    StartOver { item: EntityId },
    /// A chat in this pane asked for its agent to be signed in.
    SignIn { chat: WeakEntity<AgentView> },
    /// The `+` was clicked: offer a choice of what the new tab runs, in a
    /// menu dropped down from the button, which is at `button`.
    NewTabMenu { button: Bounds<Pixels> },
    /// A terminal in this pane was right-clicked.
    ContextMenu {
        position: Point<Pixels>,
        item: EntityId,
        link: Option<MenuLink>,
    },
    LinkMenu(Point<Pixels>, MenuLink),
    /// An agent chat in this pane asked for a file it changed to be shown
    /// with its changes marked.
    Review {
        path: PathBuf,
        line: Option<u32>,
        chat: WeakEntity<AgentView>,
    },
    /// The agent of a chat in this pane asked for a file to be shown,
    /// leaving the keyboard where it is: with the chat's changes marked,
    /// when `review` names the chat.
    Show {
        path: PathBuf,
        line: Option<u32>,
        review: Option<WeakEntity<AgentView>>,
    },
    /// A tab in this pane's header was right-clicked.
    TabMenu {
        position: Point<Pixels>,
        item: EntityId,
    },
    /// The icon of tab `item`, an agent's chat, was clicked: copy the id
    /// of the chat it has open.
    CopyChatId { item: EntityId },
    /// A tab dragged from another pane (or onto an edge) was dropped here.
    TabDropped {
        item: EntityId,
        from: EntityId,
        placement: TabPlacement,
    },
}

/// Where a dropped tab should go in the pane it was dropped on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabPlacement {
    /// Before the tab currently at this index.
    Before(usize),
    /// After the last tab.
    End,
    /// In a new pane split off on this side.
    Split(Direction),
}

/// Zoom levels a tab steps through, as a share of its normal size.
const ZOOM_LEVELS: [f32; 13] = [
    0.5, 0.67, 0.75, 0.8, 0.9, 1., 1.1, 1.25, 1.5, 1.75, 2., 2.5, 3.,
];

/// A change to the zoom of a tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoomChange {
    In,
    Out,
    Reset,
}

/// The zoom that `change` leads to from `zoom`. One that falls between two
/// levels steps to the next level in that direction.
pub fn zoomed(zoom: f32, change: ZoomChange) -> f32 {
    const NEAR: f32 = 0.001;
    let (smallest, largest) = (ZOOM_LEVELS[0], ZOOM_LEVELS[ZOOM_LEVELS.len() - 1]);
    match change {
        ZoomChange::In => ZOOM_LEVELS
            .into_iter()
            .find(|level| *level > zoom + NEAR)
            .unwrap_or(largest),
        ZoomChange::Out => ZOOM_LEVELS
            .into_iter()
            .rev()
            .find(|level| *level < zoom - NEAR)
            .unwrap_or(smallest),
        ZoomChange::Reset => 1.,
    }
}

/// Keeps a zoom (one read back from disk, say) within the levels.
pub fn clamp_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() {
        zoom.clamp(ZOOM_LEVELS[0], ZOOM_LEVELS[ZOOM_LEVELS.len() - 1])
    } else {
        1.
    }
}

/// Whether a zoom is the normal size, which tabs do not mention.
pub fn is_normal_zoom(zoom: f32) -> bool {
    (zoom - 1.).abs() < 0.001
}

/// Narrowest and widest a tab can be dragged to.
const TAB_MIN_WIDTH: f32 = 72.;
const TAB_MAX_WIDTH: f32 = 640.;

/// Keeps a tab width, given at the normal size, within the range.
pub fn clamp_tab_width(width: Pixels) -> Pixels {
    use gpui::px;
    if f32::from(width).is_finite() {
        width.clamp(px(TAB_MIN_WIDTH), px(TAB_MAX_WIDTH))
    } else {
        px(TAB_MIN_WIDTH)
    }
}

/// The payload carried while a tab's right edge is dragged to resize it.
struct TabResize {
    item: EntityId,
    /// The tab's width and the pointer's x when the drag began, taken on its
    /// first move. Working from these rather than from where the tab now
    /// starts keeps the edge steady while tabs to its left shrink.
    start: Cell<Option<(Pixels, Pixels)>>,
}

/// The payload carried while a tab is being dragged.
#[derive(Clone)]
pub struct DraggedTab {
    pane: EntityId,
    item: EntityId,
    /// Whether the tab shows a file, which only the file viewer takes.
    file: bool,
    title: SharedString,
    glyph: &'static str,
    color: Rgba,
}

/// The chip that follows the pointer during a tab drag.
struct TabPreview(DraggedTab);

impl Render for TabPreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(28.))
            .max_w(px(230.))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(6.))
            .bg(theme::bg_active())
            .border_1()
            .border_color(theme::border_strong())
            .text_size(theme::ui_text_size())
            .font_family(theme::UI_FONT)
            .text_color(theme::text())
            .shadow_md()
            .opacity(0.92)
            .child(icon(self.0.glyph, px(13.), self.0.color))
            .child(div().min_w_0().truncate().child(self.0.title.clone()))
    }
}

/// The part of a pane's body a dragged tab is hovering over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropZone {
    /// Join this pane's tabs.
    Center,
    /// Split a new pane off on this side.
    Edge(Direction),
}

/// Edges claim the outer quarter of the pane; the middle joins its tabs.
pub fn drop_zone(bounds: Bounds<Pixels>, position: Point<Pixels>) -> Option<DropZone> {
    if !bounds.contains(&position) || bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
        return None;
    }
    let x = (position.x - bounds.left()) / bounds.size.width;
    let y = (position.y - bounds.top()) / bounds.size.height;
    let edges = [
        (x, Direction::Left),
        (1. - x, Direction::Right),
        (y, Direction::Up),
        (1. - y, Direction::Down),
    ];
    let (distance, direction) = edges
        .into_iter()
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .expect("four edges");
    Some(if distance < 0.25 {
        DropZone::Edge(direction)
    } else {
        DropZone::Center
    })
}

pub struct Pane {
    items: Vec<PaneItem>,
    active: usize,
    /// Whether this is the pane that sidebar actions and shortcuts target.
    is_active: bool,
    focus_handle: FocusHandle,
    subscriptions: HashMap<EntityId, Subscription>,
    /// Where a tab being dragged over this pane's body would land.
    drop_zone: Option<DropZone>,
    /// Where the `+` was last drawn, so the new-tab menu can drop down from it.
    new_tab_button: Rc<Cell<Bounds<Pixels>>>,
    /// Widths tabs were dragged to, at the normal size (they are drawn at
    /// the app's scale); a tab not here sizes itself to its title.
    tab_widths: HashMap<EntityId, Pixels>,
    /// Tabs, in this pane or any other, that show a pinned chat, as the
    /// workspace last worked out. They lead the strip, in the order they
    /// were pinned in.
    pinned: HashSet<EntityId>,
    /// Whether this is the file viewer, which holds only files and the
    /// panes beside it none.
    holds_files: bool,
    /// The tab whose chat id was just copied, which shows a check in place
    /// of its icon until the task clears it.
    copied: Option<(EntityId, Task<()>)>,
}

/// How long a tab shows that its chat id was copied.
const COPIED_FOR: Duration = Duration::from_millis(1200);

impl EventEmitter<PaneEvent> for Pane {}

impl Focusable for Pane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Icon and tint for a terminal, by the agent it runs.
pub fn terminal_glyph(agent: Option<Agent>) -> (&'static str, gpui::Rgba) {
    match agent {
        Some(Agent::Claude) => ("sparkle", theme::claude()),
        Some(Agent::Codex) => ("sparkle", theme::codex()),
        None => ("terminal", theme::text_faint()),
    }
}

pub fn status_color(status: Status) -> Option<gpui::Rgba> {
    match status {
        Status::Working => Some(theme::green()),
        Status::Attention => Some(theme::yellow()),
        Status::Done => Some(theme::accent()),
        Status::Idle => None,
    }
}

/// A small square button holding one icon.
pub fn icon_button(
    id: impl Into<gpui::ElementId>,
    name: &'static str,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .size(px(24.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .cursor_pointer()
        .hover(|style| style.bg(theme::bg_active()))
        .child(icon(name, px(14.), theme::text_muted()))
}

impl Pane {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        cx.on_focus_in(&focus_handle, window, |_, _, cx| {
            cx.emit(PaneEvent::Focused);
            cx.notify();
        })
        .detach();
        Self {
            items: Vec::new(),
            active: 0,
            is_active: false,
            focus_handle,
            subscriptions: HashMap::new(),
            drop_zone: None,
            new_tab_button: Rc::default(),
            tab_widths: HashMap::new(),
            pinned: HashSet::new(),
            holds_files: false,
            copied: None,
        }
    }

    /// The file viewer: a pane for files only, with no buttons for new
    /// tabs or splits.
    pub fn file_viewer(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            holds_files: true,
            ..Self::new(window, cx)
        }
    }

    /// Whether a dragged tab may be dropped here: files go only to the file
    /// viewer, and terminals and chats only to the other panes.
    fn takes(&self, tab: &DraggedTab) -> bool {
        tab.file == self.holds_files
    }

    /// Says which tabs show a pinned chat, and moves this pane's to the
    /// left of the strip. A tab just pinned goes after the ones pinned
    /// before it; one just unpinned, after the ones still pinned.
    pub fn set_pinned(&mut self, pinned: HashSet<EntityId>, cx: &mut Context<Self>) {
        if self.pinned == pinned {
            return;
        }
        self.pinned = pinned;
        cx.notify();
        let leading: Vec<bool> = self
            .items
            .iter()
            .map(|item| self.pinned.contains(&item.entity_id()))
            .collect();
        let order = pinned_first(&leading);
        if order.iter().enumerate().all(|(to, from)| to == *from) {
            return;
        }
        let active = self.active_item().map(PaneItem::entity_id);
        self.items = order.iter().map(|&from| self.items[from].clone()).collect();
        if let Some(active) = active.and_then(|active| self.index_of(active)) {
            self.active = active;
        }
        cx.emit(PaneEvent::Changed);
    }

    /// Where tab `id`, asked to go before the tab at `index` among the
    /// others, may go: a tab showing a pinned chat stays among the others
    /// at the left of the strip, and any other tab stays after them.
    fn allowed_index(&self, index: usize, id: EntityId) -> usize {
        let pinned = self
            .items
            .iter()
            .filter(|item| item.entity_id() != id && self.pinned.contains(&item.entity_id()))
            .count();
        within_its_group(index, self.pinned.contains(&id), pinned)
    }

    /// The width a tab was dragged to, if it was.
    pub fn tab_width(&self, id: EntityId) -> Option<Pixels> {
        self.tab_widths.get(&id).copied()
    }

    /// Gives a tab a width of its own, or with `None` lets it size itself
    /// to its title again.
    pub fn set_tab_width(&mut self, id: EntityId, width: Option<Pixels>, cx: &mut Context<Self>) {
        match width {
            Some(width) => self.tab_widths.insert(id, clamp_tab_width(width)),
            None => self.tab_widths.remove(&id),
        };
        cx.notify();
    }

    /// Zooms the tab that is showing, if it can be.
    pub fn zoom_active(&mut self, change: ZoomChange, cx: &mut Context<Self>) {
        let Some(item) = self.active_item().cloned() else {
            return;
        };
        if let Some(zoom) = item.zoom(cx) {
            item.set_zoom(zoomed(zoom, change), cx);
            // The tab shows the zoom.
            cx.notify();
        }
    }

    /// Shows for a moment that tab `item`'s chat id was copied.
    pub fn show_copied(&mut self, item: EntityId, cx: &mut Context<Self>) {
        let clear = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_FOR).await;
            this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            })
            .ok();
        });
        self.copied = Some((item, clear));
        cx.notify();
    }

    pub fn set_active(&mut self, is_active: bool, cx: &mut Context<Self>) {
        if self.is_active != is_active {
            self.is_active = is_active;
            cx.notify();
        }
    }

    pub fn items(&self) -> &[PaneItem] {
        &self.items
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    pub fn active_item(&self) -> Option<&PaneItem> {
        self.items.get(self.active)
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn index_of_file(&self, path: &Path, cx: &App) -> Option<usize> {
        self.items.iter().position(|item| match item {
            PaneItem::File(file) => file.read(cx).path() == path,
            PaneItem::Terminal(_) | PaneItem::Agent(_) => false,
        })
    }

    pub fn index_of_session(&self, session_id: &str, cx: &App) -> Option<usize> {
        self.items.iter().position(|item| match item {
            PaneItem::Terminal(terminal) => {
                terminal.read(cx).session_id.as_deref() == Some(session_id)
            }
            PaneItem::Agent(agent) => agent.read(cx).session_id.as_deref() == Some(session_id),
            PaneItem::File(_) => false,
        })
    }

    pub fn index_of(&self, id: EntityId) -> Option<usize> {
        self.items.iter().position(|item| item.entity_id() == id)
    }

    /// Adds a tab after the active one and switches to it.
    pub fn add_item(&mut self, item: PaneItem, window: &mut Window, cx: &mut Context<Self>) {
        let index = if self.items.is_empty() {
            0
        } else {
            self.active + 1
        };
        self.insert_item(index, item, window, cx);
    }

    /// Adds a tab at `index` (clamped to the end) and switches to it.
    pub fn insert_item(
        &mut self,
        index: usize,
        item: PaneItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let PaneItem::Terminal(terminal) = &item {
            let subscription = cx.subscribe_in(
                terminal,
                window,
                |this, terminal, event: &TerminalEvent, window, cx| match event {
                    // Its shell ended: there is nothing to bring back.
                    TerminalEvent::Closed => {
                        if let Some(index) = this.index_of(terminal.entity_id()) {
                            this.remove_item(index, false, window, cx);
                        }
                    }
                    TerminalEvent::TitleChanged => {
                        cx.emit(PaneEvent::Changed);
                        cx.notify();
                    }
                    TerminalEvent::Open(target) => cx.emit(PaneEvent::Open(target.clone())),
                    TerminalEvent::ContextMenu { position, link } => {
                        cx.emit(PaneEvent::ContextMenu {
                            position: *position,
                            item: terminal.entity_id(),
                            link: link.clone(),
                        })
                    }
                },
            );
            self.subscriptions
                .insert(terminal.entity_id(), subscription);
        }
        if let PaneItem::Agent(agent) = &item {
            let subscription = cx.subscribe(agent, |_, agent, event: &AgentEvent, cx| match event {
                AgentEvent::TitleChanged => {
                    cx.emit(PaneEvent::Changed);
                    cx.notify();
                }
                AgentEvent::Open(target) => cx.emit(PaneEvent::Open(target.clone())),
                AgentEvent::LinkMenu(position, link) => {
                    cx.emit(PaneEvent::LinkMenu(*position, link.clone()))
                }
                AgentEvent::Review { path, line } => cx.emit(PaneEvent::Review {
                    path: path.clone(),
                    line: *line,
                    chat: agent.downgrade(),
                }),
                AgentEvent::NewChat { agent, model } => cx.emit(PaneEvent::NewChat {
                    agent: *agent,
                    model: model.clone(),
                }),
                AgentEvent::Show { path, line, review } => cx.emit(PaneEvent::Show {
                    path: path.clone(),
                    line: *line,
                    review: review.then(|| agent.downgrade()),
                }),
                AgentEvent::StartOver => cx.emit(PaneEvent::StartOver {
                    item: agent.entity_id(),
                }),
                AgentEvent::SignIn => cx.emit(PaneEvent::SignIn {
                    chat: agent.downgrade(),
                }),
            });
            self.subscriptions.insert(agent.entity_id(), subscription);
        }
        let index = self.allowed_index(index.min(self.items.len()), item.entity_id());
        self.items.insert(index, item);
        self.activate(index, window, cx);
    }

    /// Puts `replacement` in tab `id`'s place, pinned if that was, and
    /// closes that tab.
    pub fn replace_item(
        &mut self,
        id: EntityId,
        replacement: PaneItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.index_of(id) else {
            return;
        };
        if self.pinned.contains(&id) {
            self.pinned.insert(replacement.entity_id());
        }
        // Added beside the old tab before that is closed: closing it
        // first could empty the pane, which would close the pane too.
        self.insert_item(index + 1, replacement, window, cx);
        self.remove_item(index, false, window, cx);
    }

    /// Removes a tab without closing what it shows, so it can be placed in
    /// another pane.
    pub fn take_item(
        &mut self,
        id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<PaneItem> {
        let index = self.index_of(id)?;
        let had_focus = self.focus_handle.contains_focused(window, cx);
        let item = self.items.remove(index);
        self.subscriptions.remove(&id);
        self.tab_widths.remove(&id);
        if self.items.is_empty() {
            self.active = 0;
            cx.emit(PaneEvent::Emptied);
        } else {
            if index < self.active || self.active >= self.items.len() {
                self.active = self.active.saturating_sub(1);
            }
            if had_focus {
                window.focus(&self.items[self.active].focus_handle(cx));
            }
        }
        cx.emit(PaneEvent::Changed);
        cx.notify();
        Some(item)
    }

    /// Moves one of this pane's own tabs so it sits before the tab that is
    /// currently at `before` (or at the end).
    fn reorder(
        &mut self,
        id: EntityId,
        before: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(from) = self.index_of(id) else {
            return;
        };
        let to = self.allowed_index(reordered_index(from, before, self.items.len()), id);
        if to != from {
            let item = self.items.remove(from);
            self.items.insert(to, item);
        }
        self.activate(to, window, cx);
    }

    /// A dragged tab was dropped on the tab strip.
    fn drop_on_tabs(
        &mut self,
        tab: &DraggedTab,
        before: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_zone = None;
        if tab.pane == cx.entity_id() {
            self.reorder(tab.item, before.unwrap_or(self.items.len()), window, cx);
        } else {
            cx.emit(PaneEvent::TabDropped {
                item: tab.item,
                from: tab.pane,
                placement: before.map_or(TabPlacement::End, TabPlacement::Before),
            });
        }
    }

    /// A dragged tab was dropped on the pane's contents.
    fn drop_on_body(&mut self, tab: &DraggedTab, window: &mut Window, cx: &mut Context<Self>) {
        let zone = self.drop_zone.take().unwrap_or(DropZone::Center);
        cx.notify();
        let own = tab.pane == cx.entity_id();
        match zone {
            // Dropping a tab on its own pane changes nothing.
            DropZone::Center if own => {
                if let Some(index) = self.index_of(tab.item) {
                    self.activate(index, window, cx);
                }
            }
            DropZone::Center => cx.emit(PaneEvent::TabDropped {
                item: tab.item,
                from: tab.pane,
                placement: TabPlacement::End,
            }),
            DropZone::Edge(direction) => cx.emit(PaneEvent::TabDropped {
                item: tab.item,
                from: tab.pane,
                placement: TabPlacement::Split(direction),
            }),
        }
    }

    /// Shows a tab and gives it keyboard focus.
    pub fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.items.len() {
            return;
        }
        self.active = index;
        window.focus(&self.items[index].focus_handle(cx));
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    pub fn focus_active(&self, window: &mut Window, cx: &App) {
        match self.active_item() {
            Some(item) => window.focus(&item.focus_handle(cx)),
            None => window.focus(&self.focus_handle),
        }
    }

    /// Closes tab `index` because the user asked to. The window keeps it
    /// for a while, so `⌘Z` can bring it back.
    pub fn close_item(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.remove_item(index, true, window, cx);
    }

    /// Takes tab `index` away. `by_hand` when the user closed it, which
    /// hands it on to be kept for `⌘Z`; otherwise it ends here.
    fn remove_item(
        &mut self,
        index: usize,
        by_hand: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index >= self.items.len() {
            return;
        }
        let had_focus = self.focus_handle.contains_focused(window, cx);
        let item = self.items.remove(index);
        self.subscriptions.remove(&item.entity_id());
        let width = self.tab_widths.remove(&item.entity_id());
        // Said before `Emptied`, so the window knows which tab emptied the
        // pane when it removes the pane.
        if by_hand {
            cx.emit(PaneEvent::Closed { item, index, width });
        } else {
            drop(item);
        }

        if self.items.is_empty() {
            self.active = 0;
            cx.emit(PaneEvent::Emptied);
        } else {
            if index < self.active || self.active >= self.items.len() {
                self.active = self.active.saturating_sub(1);
            }
            if had_focus {
                window.focus(&self.items[self.active].focus_handle(cx));
            }
        }
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    pub fn close_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_item(self.active, window, cx);
    }

    /// Moves tab `id` to place `index` (clamped to the end), keeping
    /// pinned tabs first, and shows it.
    pub fn move_item(
        &mut self,
        id: EntityId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(from) = self.index_of(id) else {
            return;
        };
        // `reorder` places it before the tab now at `before`.
        let before = if index > from { index + 1 } else { index };
        self.reorder(id, before, window, cx);
    }

    /// Cycles tabs; `delta` is +1 or -1.
    pub fn cycle(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.items.len() as isize;
        if count > 1 {
            let next = (self.active as isize + delta).rem_euclid(count) as usize;
            self.activate(next, window, cx);
        }
    }

    /// Shows the tab `delta` places along, going round at the ends, without
    /// moving focus to it: for flipping through a pane's tabs while the
    /// summaries over the panes have focus.
    pub fn show_next(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.items.len() as isize;
        if count > 1 {
            self.active = (self.active as isize + delta).rem_euclid(count) as usize;
            cx.emit(PaneEvent::Changed);
            cx.notify();
        }
    }

    fn render_tab(
        &self,
        index: usize,
        pane_focused: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let item = &self.items[index];
        let active = index == self.active;
        let title = item.title(cx);
        // The icon of a tab running an agent copies the id of its chat: a
        // page knows whether it has one yet; a terminal's chat is worked
        // out on the click.
        let (glyph_name, glyph_color, status, copies) = match item {
            PaneItem::Terminal(terminal) => {
                let terminal = terminal.read(cx);
                let (name, color) = terminal_glyph(terminal.agent);
                (name, color, status_color(terminal.status()), terminal.agent.is_some())
            }
            PaneItem::Agent(agent) => {
                let agent = agent.read(cx);
                let (name, color) = terminal_glyph(Some(agent.agent));
                (name, color, status_color(agent.status()), agent.session_id.is_some())
            }
            PaneItem::File(_) => ("file", theme::text_faint(), None, false),
        };
        let item_id = item.entity_id();
        let copied = self.copied.as_ref().is_some_and(|(copied, _)| *copied == item_id);
        let glyph = div()
            .id(("tab-glyph", index))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            // A box round the icon to show it can be clicked, drawn over
            // the gap beside it so the tab is laid out as before.
            .size(px(19.))
            .m(px(-3.))
            .rounded(px(4.))
            .child(if copied {
                icon("check", px(13.), theme::green())
            } else {
                icon(glyph_name, px(13.), glyph_color)
            })
            .when(copies, |glyph| {
                glyph
                    .hover(|style| style.bg(theme::bg_active()))
                    .tooltip(|_, cx| cx.new(|_| TextTip("Copy thread ID".into())).into())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.stop_propagation();
                        cx.emit(PaneEvent::CopyChatId { item: item_id });
                    }))
            });
        let width = self.tab_width(item_id);
        let zoom = item.zoom(cx).filter(|zoom| !is_normal_zoom(*zoom));
        let dragged = DraggedTab {
            pane: cx.entity_id(),
            item: item.entity_id(),
            file: matches!(item, PaneItem::File(_)),
            title: title.clone(),
            glyph: glyph_name,
            color: glyph_color,
        };

        div()
            .id(("tab", index))
            .group("tab")
            .h_full()
            .map(|tab| match width {
                // A tab dragged to a width keeps it; the strip scrolls.
                Some(width) => tab.flex_none().w(width * scale::get()),
                // Others shrink to share the strip before it has to scroll.
                None => tab.flex_shrink().min_w(px(96.)).max_w(px(230.)),
            })
            .flex()
            .items_center()
            .gap(px(6.))
            .pl(px(10.))
            .pr(px(6.))
            .relative()
            .border_r_1()
            .border_color(theme::border())
            .cursor_pointer()
            .map(|tab| {
                if active {
                    tab.bg(theme::bg_app()).text_color(theme::text())
                } else {
                    tab.text_color(theme::text_muted())
                        .hover(|style| style.bg(theme::bg_hover()))
                }
            })
            // The focused pane's active tab carries an accent line.
            .when(active && pane_focused, |tab| {
                tab.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(2.))
                        .bg(theme::accent()),
                )
            })
            .child(glyph)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    // In a tab wider than its title, the close button stays
                    // at the right.
                    .when(width.is_some(), |label| label.flex_grow())
                    .child(title),
            )
            .when(self.pinned.contains(&item_id), |tab| {
                tab.child(icon("pin-filled", px(11.), theme::text_faint()).flex_none())
            })
            .when_some(zoom, |tab, zoom| {
                tab.child(
                    div()
                        .id(("tab-zoom", index))
                        .flex_none()
                        .px(px(3.))
                        .rounded(px(3.))
                        .text_size(px(10.5))
                        .text_color(theme::text_faint())
                        .hover(|style| style.bg(theme::bg_active()).text_color(theme::text_muted()))
                        .child(format!("{:.0}%", zoom * 100.))
                        // Clicking the zoom puts the tab back to normal size.
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            let item = this.items.iter().find(|item| item.entity_id() == item_id);
                            if let Some(item) = item.cloned() {
                                item.set_zoom(1., cx);
                                cx.notify();
                            }
                        })),
                )
            })
            .when_some(status, |tab, color| {
                tab.child(div().flex_none().size(px(6.)).rounded_full().bg(color))
            })
            .child(
                div()
                    .id(("tab-close", index))
                    .size(px(18.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .when(!active, |close| {
                        close
                            .invisible()
                            .group_hover("tab", |style| style.visible())
                    })
                    .hover(|style| style.bg(theme::bg_active()))
                    .child(icon("close", px(11.), theme::text_muted()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_item(index, window, cx);
                    })),
            )
            // Dragging the right edge sets the tab's width; a double-click
            // there lets it size itself again.
            .child(
                div()
                    .id(("tab-edge", index))
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(px(5.))
                    .cursor_col_resize()
                    .on_drag(
                        TabResize {
                            item: item_id,
                            start: Cell::new(None),
                        },
                        |_, _, _, cx| cx.new(|_| EmptyView),
                    )
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        if event.click_count() == 2 {
                            cx.stop_propagation();
                            this.set_tab_width(item_id, None, cx);
                        }
                    })),
            )
            .on_drag_move::<TabResize>(cx.listener(
                move |this, event: &DragMoveEvent<TabResize>, _, cx| {
                    let resize = event.drag(cx);
                    if resize.item != item_id {
                        return;
                    }
                    let x = event.event.position.x;
                    let (start_width, start_x) = match resize.start.get() {
                        Some(start) => start,
                        None => {
                            let start = (event.bounds.size.width, x);
                            resize.start.set(Some(start));
                            start
                        }
                    };
                    // Measured on screen; kept at the normal size.
                    let width = clamp_tab_width((start_width + (x - start_x)) / scale::get());
                    if this.tab_width(item_id) != Some(width) {
                        this.tab_widths.insert(item_id, width);
                        cx.notify();
                    }
                },
            ))
            .on_click(cx.listener(move |this, _, window, cx| this.activate(index, window, cx)))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| this.close_item(index, window, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |_, event: &MouseDownEvent, _, cx| {
                    // Keep the strip behind from opening the active tab's menu.
                    cx.stop_propagation();
                    cx.emit(PaneEvent::TabMenu {
                        position: event.position,
                        item: item_id,
                    });
                }),
            )
            // Tabs can be dragged to reorder them, onto another pane to move
            // them there, or onto a pane's edge to split it.
            .on_drag(dragged, |tab, _, _, cx| cx.new(|_| TabPreview(tab.clone())))
            .can_drop(takes_tab(self.holds_files))
            .drag_over::<DraggedTab>(|style, _, _, _| style.bg(theme::bg_active()))
            .on_drop(cx.listener(move |this, tab: &DraggedTab, window, cx| {
                this.drop_on_tabs(tab, Some(index), window, cx)
            }))
    }

    fn render_tab_bar(
        &self,
        pane_focused: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let tabs: Vec<AnyElement> = (0..self.items.len())
            .map(|index| self.render_tab(index, pane_focused, cx).into_any_element())
            .collect();
        let new_tab_button = self.new_tab_button.clone();
        div()
            .h(theme::tab_height())
            .flex_none()
            .flex()
            .items_center()
            .bg(theme::bg_tabbar())
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .id("tabs")
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .overflow_x_scroll()
                    .children(tabs)
                    // Right-clicking the empty part of the strip is about the
                    // tab that is showing.
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            if let Some(item) = this.active_item() {
                                cx.emit(PaneEvent::TabMenu {
                                    position: event.position,
                                    item: item.entity_id(),
                                });
                            }
                        }),
                    )
                    // The empty part of the strip takes drops at the end.
                    .can_drop(takes_tab(self.holds_files))
                    .drag_over::<DraggedTab>(|style, _, _, _| style.bg(theme::bg_hover()))
                    .on_drop(cx.listener(|this, tab: &DraggedTab, window, cx| {
                        this.drop_on_tabs(tab, None, window, cx)
                    })),
            )
            // The file viewer only ever gets files opened into it.
            .when(!self.holds_files, |bar| {
                bar.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(1.))
                        .px(px(4.))
                        .child(
                            icon_button("new-terminal", "plus")
                                .relative()
                                .child(
                                    canvas(
                                        move |bounds, _, _| new_tab_button.set(bounds),
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size_full(),
                                )
                                // A click offers an agent or a shell; Shift-click
                                // opens a shell straight away.
                                .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                                    if event.modifiers().shift {
                                        cx.emit(PaneEvent::NewTerminal);
                                    } else {
                                        cx.emit(PaneEvent::NewTabMenu {
                                            button: this.new_tab_button.get(),
                                        });
                                    }
                                })),
                        )
                        .child(icon_button("split-right", "split-right").on_click(
                            cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Split(Direction::Right))),
                        ))
                        .child(icon_button("split-down", "split-down").on_click(
                            cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Split(Direction::Down))),
                        )),
                )
            })
    }
}

impl Render for Pane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !cx.has_active_drag() {
            self.drop_zone = None;
        }
        // Shade the part of the pane a dragged tab would land in.
        let drop_overlay = self.drop_zone.map(|zone| {
            let overlay = div()
                .absolute()
                .bg(Rgba {
                    a: 0.16,
                    ..theme::accent()
                })
                .border_1()
                .border_color(theme::accent());
            match zone {
                DropZone::Center => overlay.inset_0(),
                DropZone::Edge(Direction::Left) => overlay.top_0().bottom_0().left_0().w_1_2(),
                DropZone::Edge(Direction::Right) => overlay.top_0().bottom_0().right_0().w_1_2(),
                DropZone::Edge(Direction::Up) => overlay.left_0().right_0().top_0().h_1_2(),
                DropZone::Edge(Direction::Down) => overlay.left_0().right_0().bottom_0().h_1_2(),
            }
        });
        let pane_focused = self.is_active;
        let body = match self.active_item() {
            Some(PaneItem::Terminal(terminal)) => terminal.clone().into_any_element(),
            Some(PaneItem::File(file)) => file.clone().into_any_element(),
            Some(PaneItem::Agent(agent)) => agent.clone().into_any_element(),
            None if self.holds_files => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::text_faint())
                .child("No open files")
                .into_any_element(),
            None => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .text_color(theme::text_faint())
                .child("No open tabs")
                .child(div().text_size(px(11.5)).child(crate::platform::keys(
                    "⌘T new terminal · click a file or chat in the sidebar",
                    "Ctrl+Shift+T new terminal · click a file or chat in the sidebar",
                )))
                .into_any_element(),
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg_app())
            .track_focus(&self.focus_handle)
            // Leave Ctrl+number to the shell in a single-tab terminal.
            .when(self.items.len() > 1, |pane| {
                pane.key_context("MultiTabPane").on_action(
                    cx.listener(|this, tab: &SelectTab, window, cx| {
                        this.activate(tab.0, window, cx)
                    }),
                )
            })
            .child(self.render_tab_bar(pane_focused, cx))
            .child(
                div()
                    .id("pane-body")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    // Dim every pane but the active one, like a multiplexer.
                    .when(!pane_focused, |body| body.opacity(0.72))
                    .child(body)
                    .children(drop_overlay)
                    .on_drag_move::<DraggedTab>(cx.listener(
                        |this, event: &DragMoveEvent<DraggedTab>, _, cx| {
                            let zone = if this.takes(event.drag(cx)) {
                                drop_zone(event.bounds, event.event.position)
                            } else {
                                None
                            };
                            // The file viewer is not split: a tab dropped
                            // anywhere on it joins its tabs.
                            let zone = match zone {
                                Some(DropZone::Edge(_)) if this.holds_files => Some(DropZone::Center),
                                zone => zone,
                            };
                            if this.drop_zone != zone {
                                this.drop_zone = zone;
                                cx.notify();
                            }
                        },
                    ))
                    .can_drop(takes_tab(self.holds_files))
                    .on_drop(cx.listener(|this, tab: &DraggedTab, window, cx| {
                        this.drop_on_body(tab, window, cx)
                    })),
            )
    }
}

/// Lets through a dragged tab only where it may go: a file only onto the
/// file viewer (`holds_files`), anything else only onto another pane.
fn takes_tab(holds_files: bool) -> impl Fn(&dyn std::any::Any, &mut Window, &mut App) -> bool {
    move |value, _, _| {
        value
            .downcast_ref::<DraggedTab>()
            .is_none_or(|tab| tab.file == holds_files)
    }
}

/// Where a tab ends up when moved from `from` to sit before the tab that was
/// at `before`, in a strip of `len` tabs.
fn reordered_index(from: usize, before: usize, len: usize) -> usize {
    let before = before.min(len);
    // Removing the tab first shifts everything after it left by one.
    if before > from {
        before - 1
    } else {
        before
    }
}

/// The order tabs go in so that those marked in `pinned` lead, each group
/// keeping its own order: the index each place takes its tab from.
fn pinned_first(pinned: &[bool]) -> Vec<usize> {
    let (mut leading, rest): (Vec<usize>, Vec<usize>) =
        (0..pinned.len()).partition(|&index| pinned[index]);
    leading.extend(rest);
    leading
}

/// Where a tab asked to go to `index` may go when `pinned_tabs` tabs other
/// than itself lead the strip: a pinned tab no further right than the end
/// of them, any other tab no further left.
fn within_its_group(index: usize, pinned: bool, pinned_tabs: usize) -> usize {
    if pinned {
        index.min(pinned_tabs)
    } else {
        index.max(pinned_tabs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn control_numbers_select_tabs_only_in_a_focused_multi_tab_pane() {
        use gpui::{KeyContext, Keymap, Keystroke};

        let keymap = Keymap::new(tab_bindings().collect());
        let binding = |key: &str, contexts: &[&str]| {
            let stack: Vec<_> = contexts
                .iter()
                .map(|s| KeyContext::parse(s).unwrap())
                .collect();
            let input = [Keystroke::parse(key).unwrap()];
            keymap.bindings_for_input(&input, &stack).0.into_iter().next()
        };

        let terminal = &["Workspace", "MultiTabPane", "Terminal"][..];
        let viewer = &["Workspace", "MultiTabPane", "FileView"][..];
        let chat = &["Workspace", "MultiTabPane", "AgentView", "TextInput"][..];
        for focus in [terminal, viewer, chat] {
            for number in 1..=9 {
                let key = binding(&format!("ctrl-{number}"), focus).unwrap();
                assert!(key.action().partial_eq(&SelectTab(number - 1)));
            }
        }
        assert!(binding("ctrl-2", &["Workspace", "Terminal"]).is_none());
        assert!(binding("ctrl-2", &["Workspace", "TextInput"]).is_none());
        for key in ["2", "ctrl-0", "cmd-2", "alt-2", "ctrl-shift-2"] {
            assert!(binding(key, terminal).is_none());
        }
    }

    #[test]
    fn pinned_tabs_lead_the_strip() {
        // [a* b c* d]: pinning c puts it after a, before b.
        assert_eq!(pinned_first(&[true, false, true, false]), vec![0, 2, 1, 3]);
        // [a* b* c d]: unpinning a puts it after b, the one still pinned.
        assert_eq!(pinned_first(&[false, true, false, false]), vec![1, 0, 2, 3]);
        // Nothing pinned, or nothing out of place, changes nothing.
        assert_eq!(pinned_first(&[false, false]), vec![0, 1]);
        assert_eq!(pinned_first(&[true, false]), vec![0, 1]);
        assert_eq!(pinned_first(&[]), Vec::<usize>::new());
    }

    #[test]
    fn tabs_stay_on_their_side_of_the_pinned_ones() {
        // Two pinned tabs lead. A new tab asked to go after the first of
        // them goes after both; a pinned one dragged to the end stops
        // after them.
        assert_eq!(within_its_group(1, false, 2), 2);
        assert_eq!(within_its_group(5, true, 2), 2);
        // Within its own group a tab goes where it is asked.
        assert_eq!(within_its_group(0, true, 2), 0);
        assert_eq!(within_its_group(4, false, 2), 4);
    }

    #[test]
    fn dragging_a_tab_within_its_strip() {
        // [a b c d]: drop `a` on `c` puts it just before c.
        assert_eq!(reordered_index(0, 2, 4), 1);
        // Drop `d` on `b`.
        assert_eq!(reordered_index(3, 1, 4), 1);
        // Drop on itself, or on its right-hand neighbour, changes nothing.
        assert_eq!(reordered_index(1, 1, 4), 1);
        assert_eq!(reordered_index(1, 2, 4), 1);
        // Drop on the empty end of the strip.
        assert_eq!(reordered_index(0, 4, 4), 3);
        assert_eq!(reordered_index(3, 9, 4), 3);
    }

    #[test]
    fn zoom_steps_through_levels() {
        assert_eq!(zoomed(1., ZoomChange::In), 1.1);
        assert_eq!(zoomed(1., ZoomChange::Out), 0.9);
        assert_eq!(zoomed(0.67, ZoomChange::In), 0.75);
        assert_eq!(zoomed(1.75, ZoomChange::Reset), 1.);
        // It stops at either end.
        assert_eq!(zoomed(3., ZoomChange::In), 3.);
        assert_eq!(zoomed(0.5, ZoomChange::Out), 0.5);
        // A zoom between levels steps to the next one in that direction.
        assert_eq!(zoomed(1.3, ZoomChange::In), 1.5);
        assert_eq!(zoomed(1.3, ZoomChange::Out), 1.25);
    }

    #[test]
    fn saved_zooms_and_widths_are_kept_in_range() {
        assert_eq!(clamp_zoom(9.), 3.);
        assert_eq!(clamp_zoom(0.1), 0.5);
        assert_eq!(clamp_zoom(f32::NAN), 1.);
        assert_eq!(clamp_zoom(1.25), 1.25);
        assert!(is_normal_zoom(1.));
        assert!(!is_normal_zoom(1.1));
        assert_eq!(clamp_tab_width(px(10.)), px(72.));
        assert_eq!(clamp_tab_width(px(5000.)), px(640.));
        assert_eq!(clamp_tab_width(px(300.)), px(300.));
    }

    #[test]
    fn pane_body_drop_zones() {
        let bounds = Bounds::new(point(px(100.), px(50.)), size(px(400.), px(200.)));
        let zone = |x: f32, y: f32| drop_zone(bounds, point(px(x), px(y)));
        assert_eq!(zone(300., 150.), Some(DropZone::Center));
        assert_eq!(zone(120., 150.), Some(DropZone::Edge(Direction::Left)));
        assert_eq!(zone(480., 150.), Some(DropZone::Edge(Direction::Right)));
        assert_eq!(zone(300., 60.), Some(DropZone::Edge(Direction::Up)));
        assert_eq!(zone(300., 240.), Some(DropZone::Edge(Direction::Down)));
        // In a corner the nearer edge wins.
        assert_eq!(zone(110., 100.), Some(DropZone::Edge(Direction::Left)));
        // Outside the pane there is no target.
        assert_eq!(zone(50., 150.), None);
        assert_eq!(zone(300., 300.), None);
    }
}
