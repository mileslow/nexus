//! The window's root view: title bar, sidebar (terminals, files, chats) and
//! the tiled panes.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    actions, anchored, deferred, div, point, prelude::*, px, relative, AnyElement, App, Axis,
    Bounds, ClipboardItem, Context,
    DragMoveEvent, EmptyView, Entity, EntityId, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    MouseButton, MouseDownEvent, PathPromptOptions, Pixels, Point, SharedString, Task, WeakEntity,
    Window, WindowControlArea,
};

use crate::agent::{AgentOptions, AgentView};
use crate::app_state::{SavedAxis, SavedChat, SavedLayout, SavedNode, SavedTab, Store};
use crate::assets::icon;
use crate::chrome::{self, AppMenu};
use crate::file_tree::{FileTree, FileTreeEvent};
use crate::file_view::{self, FileView, FileViewEvent, Opening, ReviewStart};
use crate::find::{Find, FindNext, FindPrevious};
use crate::home::display_path;
use crate::layout::{boundary_share, Direction, Node};
use crate::links::{self, LinkTarget};
use crate::pane::{
    icon_button, is_normal_zoom, status_color, terminal_glyph, Pane, PaneEvent, PaneItem,
    TabPlacement, ZoomChange,
};
use crate::session_list::{SessionList, SessionListEvent};
use crate::sessions::{self, Agent, Session};
use crate::summary_panel::{SummaryPanel, SummaryPanelEvent, TabEntry};
use crate::terminal::{SpawnOptions, TerminalView};
use crate::theme;
use crate::theme_picker::ThemePicker;
use crate::update::UpdateBadge;
use crate::windows;

actions!(
    nexus,
    [
        NewTerminal,
        NewClaude,
        NewCodex,
        CloseTab,
        SplitRight,
        SplitDown,
        NextTab,
        PrevTab,
        NextPane,
        PrevPane,
        ToggleSidebar,
        SearchChats,
        SearchFiles,
        ShowTabSummaries,
        OpenFolder,
        NewWindow,
        Quit,
        SelectTerminal1,
        SelectTerminal2,
        SelectTerminal3,
        SelectTerminal4,
        SelectTerminal5,
        SelectTerminal6,
        SelectTerminal7,
        SelectTerminal8,
        SelectTerminal9,
        ZoomIn,
        ZoomOut,
        ResetZoom,
    ]
);

const TICK: Duration = Duration::from_millis(700);
/// Save the layout every this many ticks (about two seconds).
const SAVE_EVERY: usize = 3;
const SIDEBAR_MIN: f32 = 190.;
const SIDEBAR_MAX: f32 = 620.;
const SECTION_HEADER: f32 = 28.;
/// Shortest the file tree or the chat list may be dragged to.
const SECTION_MIN: f32 = 72.;

const SECTION_TERMINALS: usize = 0;
const SECTION_FILES: usize = 1;
const SECTION_CHATS: usize = 2;

#[derive(Clone, Copy)]
enum MenuChoice {
    Copy,
    /// Show the menu's file or folder in the system's file manager.
    Reveal,
    CopyPath,
    Split(Direction),
    Close,
    /// Bookmark the tab's chat, or take the bookmark off.
    Bookmark(bool),
    /// Pin the tab's chat to the top of the chat list, or unpin it.
    Pin(bool),
    BookmarkAndClose,
    /// Open a new tab in the menu's pane running this agent, or a shell.
    NewTab(Option<Agent>),
    /// Show an agent's chat as a page instead of in a terminal, or the
    /// other way round.
    SwitchView,
}

/// What was right-clicked to open the menu, which decides what it offers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuOrigin {
    /// A terminal's text: copy, split, close.
    TerminalText,
    /// A terminal's row in the sidebar: split, close.
    SidebarRow,
    /// A tab in a pane's header: bookmark or pin its chat, close.
    TabHeader,
    /// A file or folder, in the sidebar or above an open file: show it in
    /// the file manager, copy its path.
    Path,
    /// A pane's `+`, Shift-clicked: what to run in a new tab.
    NewTab,
}

/// Where a file that is not open yet gets its tab.
pub enum FilePlacement<'a> {
    /// In the focused pane: the file was picked in the sidebar.
    ActivePane,
    /// Out of the way of the terminal whose link was clicked: with the files
    /// already open, or failing that in a new pane beside this one.
    Beside(&'a Entity<Pane>),
}

/// Drag payload for the divider between two panes.
struct SplitDrag {
    split_id: usize,
    index: usize,
}

/// Drag payload for the sidebar's right edge.
struct SidebarDrag;

/// Drag payload for the boundary between the file tree and the chat list.
struct SectionDrag;

pub struct Workspace {
    root: PathBuf,
    focus_handle: FocusHandle,
    file_tree: Entity<FileTree>,
    sessions: Entity<SessionList>,
    center: Node<Entity<Pane>>,
    active_pane: Entity<Pane>,
    /// The pane that most recently received a file, so files gather there.
    file_pane: Option<WeakEntity<Pane>>,
    sidebar_width: Pixels,
    sidebar_visible: bool,
    collapsed: [bool; 3],
    /// The share of the height Files and Chats divide that goes to Files.
    files_share: f32,
    next_split_id: usize,
    window_active: bool,
    /// The right-click menu for a terminal (or the menu of a pane's
    /// Shift-clicked `+`), while it is open.
    item_menu: Option<ItemMenu>,
    theme_picker: Entity<ThemePicker>,
    update_badge: Entity<UpdateBadge>,
    app_menu: Entity<AppMenu>,
    ticks: usize,
    _tick: Task<()>,
    /// The pinned chats the tabs were last arranged by.
    pinned_chats: BTreeSet<String>,
    /// What each tab is about, while that panel is open.
    summary_panel: Option<Entity<SummaryPanel>>,
}

struct ItemMenu {
    position: Point<Pixels>,
    pane: Entity<Pane>,
    item: EntityId,
    origin: MenuOrigin,
    /// What was selected when the menu opened. Held here because output
    /// arriving while the menu is up can clear the selection.
    selection: Option<String>,
    /// Whether the tab is a terminal running an agent, or an agent's chat
    /// shown as a page.
    runs_agent: bool,
    /// Whether the tab is an agent's chat shown as a page.
    is_page: bool,
    /// The id of the chat that agent has open, once it can be told.
    chat: Option<String>,
    /// The file or folder the menu is about: the path that was
    /// right-clicked, or the file a tab shows.
    path: Option<PathBuf>,
    /// The button the menu dropped down from. Pressing it again closes the
    /// menu rather than closing and reopening it.
    anchor: Option<Bounds<Pixels>>,
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Workspace {
    pub fn new(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let file_tree = cx.new(|cx| FileTree::new(root.clone(), cx));
        cx.subscribe_in(
            &file_tree,
            window,
            |this, _, event: &FileTreeEvent, window, cx| match event {
                FileTreeEvent::OpenFile(path, line) => {
                    this.open_file(path.clone(), *line, FilePlacement::ActivePane, window, cx)
                }
                FileTreeEvent::Dismissed => this.focus_active_pane(window, cx),
                FileTreeEvent::Menu { position, path } => {
                    this.open_path_menu(*position, path.clone(), cx)
                }
            },
        )
        .detach();

        let sessions = cx.new(|cx| SessionList::new(root.clone(), cx));
        cx.subscribe_in(
            &sessions,
            window,
            |this, _, event: &SessionListEvent, window, cx| match event {
                SessionListEvent::Open(session) => this.open_session(session, window, cx),
                SessionListEvent::Dismissed => this.focus_active_pane(window, cx),
            },
        )
        .detach();

        cx.observe_window_activation(window, |this, window, cx| {
            this.window_active = window.is_window_active();
            if this.window_active {
                // Catch up on whatever changed while the app was in the background.
                this.file_tree.update(cx, |tree, cx| tree.refresh(cx));
                this.sessions.update(cx, |sessions, cx| sessions.rescan(cx));
                this.focus_chat(window, cx);
            }
        })
        .detach();

        let tick = cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(TICK).await;
            if this
                .update_in(cx, |this: &mut Self, _, cx| this.tick(cx))
                .is_err()
            {
                break;
            }
        });

        let pane = cx.new(|cx| {
            let mut pane = Pane::new(window, cx);
            pane.set_active(true, cx);
            pane
        });
        Self::observe_pane(&pane, window, cx);
        window.set_window_title(&window_title(&root));

        let mut this = Self {
            root,
            focus_handle: cx.focus_handle(),
            file_tree,
            sessions,
            center: Node::Leaf(pane.clone()),
            active_pane: pane.clone(),
            file_pane: None,
            sidebar_width: px(280.),
            sidebar_visible: true,
            collapsed: [false; 3],
            files_share: 0.5,
            next_split_id: 0,
            window_active: true,
            item_menu: None,
            theme_picker: cx.new(|_| ThemePicker::new()),
            update_badge: cx.new(UpdateBadge::new),
            app_menu: cx.new(|_| AppMenu::new()),
            ticks: 0,
            _tick: tick,
            pinned_chats: BTreeSet::new(),
            summary_panel: None,
        };

        // Come back the way this workspace was left, if it has been open before.
        match cx.global::<Store>().layout_for(&this.root) {
            Some(layout) => this.restore(layout, window, cx),
            None => this.spawn_terminal(&pane, None, window, cx),
        }
        this.arrange_pinned_tabs(cx);
        // Chats can be pinned from any window.
        cx.observe_global::<Store>(|this, cx| {
            if cx.global::<Store>().chat_marks().pinned != this.pinned_chats {
                this.arrange_pinned_tabs(cx);
            }
        })
        .detach();

        let root = this.root.clone();
        let handle = window.window_handle();
        cx.update_global::<Store, _>(|store, _| store.workspace_opened(&root, handle));
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            let _ = weak.update(cx, |workspace, cx| workspace.window_closing(cx));
            true
        });
        cx.on_app_quit(|workspace, cx| {
            workspace.save_layout(cx);
            async {}
        })
        .detach();
        this
    }

    // ---- remembered layout --------------------------------------------------

    /// Describes the current panes, tabs and sidebar so they can be rebuilt.
    fn snapshot(&self, cx: &App) -> SavedLayout {
        let chats = self.running_chats(cx);
        let tree = self.snapshot_node(&self.center, &chats, cx);
        SavedLayout {
            sidebar_width: f32::from(self.sidebar_width),
            sidebar_visible: self.sidebar_visible,
            collapsed: self.collapsed,
            files_share: self.files_share,
            tree,
            active_pane: self
                .panes()
                .iter()
                .position(|pane| *pane == self.active_pane)
                .unwrap_or(0),
        }
    }

    /// The chat running in each agent terminal, so it can be resumed later.
    fn running_chats(&self, cx: &App) -> HashMap<EntityId, SavedChat> {
        let mut chats = HashMap::new();
        // A chat shown as a page knows which chat it is.
        for pane in self.panes() {
            for item in pane.read(cx).items() {
                let Some(view) = item.as_agent() else { continue };
                let page = view.read(cx);
                if let Some(id) = &page.session_id {
                    chats.insert(
                        view.entity_id(),
                        SavedChat {
                            agent: page.agent,
                            id: id.clone(),
                            title: page.title(),
                        },
                    );
                }
            }
        }
        let sessions = self.sessions.read(cx);
        let agents: Vec<_> = self
            .terminals(cx)
            .into_iter()
            .filter_map(|(_, _, entity)| {
                let terminal = entity.read(cx);
                Some((entity.entity_id(), terminal.agent?, entity))
            })
            .collect();
        if agents.is_empty() {
            return chats;
        }
        // Chats already tied to a terminal, or open in any other program,
        // cannot be guessed as another terminal's chat.
        let live = sessions::live_claude_sessions();
        let mut claimed: HashSet<String> = live.values().cloned().collect();
        claimed.extend(chats.values().map(|chat| chat.id.clone()));
        let mut unknown = Vec::new();

        for (id, agent, entity) in &agents {
            let terminal = entity.read(cx);
            // Claude Code says exactly which chat a process has open, which
            // stays right after `/resume` or `/clear` inside the agent.
            let recorded = (*agent == Agent::Claude)
                .then(|| live.get(&terminal.foreground_pid()))
                .flatten()
                .and_then(|session| sessions.chat(session));
            let resumed = terminal.session_id.as_ref().map(|session| SavedChat {
                agent: *agent,
                id: session.clone(),
                title: terminal
                    .chat_title()
                    .map(str::to_owned)
                    .unwrap_or_else(|| terminal.title()),
            });
            match recorded.or(resumed) {
                Some(chat) => {
                    claimed.insert(chat.id.clone());
                    chats.insert(*id, chat);
                }
                None => unknown.push((*id, *agent, terminal.cwd(), terminal.agent_started_secs())),
            }
        }
        for (id, agent, cwd, started) in unknown {
            let Some(started) = started else { continue };
            if let Some(chat) = sessions.infer_chat(agent, &cwd, started, &claimed) {
                claimed.insert(chat.id.clone());
                chats.insert(id, chat);
            }
        }
        chats
    }

    fn snapshot_node(
        &self,
        node: &Node<Entity<Pane>>,
        chats: &HashMap<EntityId, SavedChat>,
        cx: &App,
    ) -> SavedNode {
        match node {
            Node::Leaf(pane) => {
                let pane = pane.read(cx);
                let tabs = pane
                    .items()
                    .iter()
                    .map(|item| {
                        let width = pane.tab_width(item.entity_id()).map(f32::from);
                        let zoom = item.zoom(cx).filter(|zoom| !is_normal_zoom(*zoom));
                        match item {
                            PaneItem::Terminal(terminal) => SavedTab::Terminal {
                                cwd: terminal.read(cx).cwd(),
                                chat: chats.get(&terminal.entity_id()).cloned(),
                                view: None,
                                width,
                                zoom,
                            },
                            PaneItem::Agent(view) => SavedTab::Terminal {
                                cwd: view.read(cx).cwd(),
                                chat: chats.get(&view.entity_id()).cloned(),
                                view: Some(view.read(cx).agent),
                                width,
                                zoom,
                            },
                            PaneItem::File(file) => SavedTab::File {
                                path: file.read(cx).path().to_path_buf(),
                                width,
                                zoom,
                            },
                        }
                    })
                    .collect();
                SavedNode::Pane {
                    tabs,
                    active: pane.active_index(),
                }
            }
            Node::Split {
                axis,
                children,
                sizes,
                ..
            } => SavedNode::Split {
                axis: match axis {
                    Axis::Horizontal => SavedAxis::Horizontal,
                    Axis::Vertical => SavedAxis::Vertical,
                },
                sizes: sizes.clone(),
                children: children
                    .iter()
                    .map(|child| self.snapshot_node(child, chats, cx))
                    .collect(),
            },
        }
    }

    fn save_layout(&mut self, cx: &mut Context<Self>) {
        let layout = self.snapshot(cx);
        if cx.global::<Store>().layout_for(&self.root).as_ref() != Some(&layout) {
            let root = self.root.clone();
            cx.update_global::<Store, _>(|store, _| store.save_layout(&root, layout));
        }
    }

    /// The user is closing this workspace's window.
    fn window_closing(&mut self, cx: &mut Context<Self>) {
        self.save_layout(cx);
        let root = self.root.clone();
        cx.update_global::<Store, _>(|store, _| store.workspace_closed(&root));
    }

    /// Rebuilds panes, tabs and sidebar from a remembered layout. Terminals
    /// start fresh shells in their old folders; chats are resumed.
    fn restore(&mut self, layout: SavedLayout, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_width = px(layout.sidebar_width.clamp(SIDEBAR_MIN, SIDEBAR_MAX));
        self.sidebar_visible = layout.sidebar_visible;
        self.collapsed = layout.collapsed;
        if layout.files_share.is_finite() {
            self.files_share = layout.files_share.clamp(0.05, 0.95);
        }
        self.center = self.restore_node(&layout.tree, window, cx);

        let panes = self.panes();
        let active = panes
            .get(layout.active_pane)
            .or_else(|| panes.first())
            .cloned()
            .expect("a layout always has a pane");
        self.active_pane = active.clone();
        active.update(cx, |pane, cx| pane.set_active(true, cx));
        // A workspace with nothing in it would be a dead end.
        if panes.iter().all(|pane| pane.read(cx).is_empty()) {
            self.spawn_terminal(&active, None, window, cx);
        }
        self.sync_open_sessions(cx);
        active.read(cx).focus_active(window, cx);
    }

    fn restore_node(
        &mut self,
        node: &SavedNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Node<Entity<Pane>> {
        match node {
            SavedNode::Pane { tabs, active } => {
                let pane = self.create_pane(window, cx);
                for tab in tabs {
                    let opened = pane.read(cx).items().len();
                    match tab {
                        SavedTab::Terminal {
                            cwd,
                            chat,
                            view: Some(agent),
                            ..
                        } => {
                            let options = AgentOptions {
                                agent: *agent,
                                cwd: cwd.clone(),
                                resume: chat.as_ref().map(|chat| chat.id.clone()),
                                title: chat.as_ref().map(|chat| chat.title.clone()),
                            };
                            self.add_agent_view(&pane, options, window, cx);
                        }
                        SavedTab::Terminal { cwd, chat, .. } => {
                            let options = SpawnOptions {
                                cwd: cwd.clone(),
                                command: chat
                                    .as_ref()
                                    .map(|chat| sessions::resume_command(chat.agent, &chat.id)),
                                label: chat.as_ref().map(|chat| chat.title.clone()),
                                agent: chat.as_ref().map(|chat| chat.agent),
                                session_id: chat.as_ref().map(|chat| chat.id.clone()),
                                workspace_root: self.root.clone(),
                            };
                            self.spawn_terminal(&pane, Some(options), window, cx);
                        }
                        SavedTab::File { path, .. } => {
                            // Coming back must not start other programs.
                            if path.is_file() && file_view::opening_for(path) == Opening::Here {
                                let view = self.new_file_view(path.clone(), None, window, cx);
                                pane.update(cx, |pane, cx| {
                                    pane.add_item(PaneItem::File(view), window, cx)
                                });
                            }
                        }
                    }
                    // A tab that came back (a file may have gone) is the one
                    // just added, which is showing.
                    pane.update(cx, |pane, cx| {
                        if pane.items().len() <= opened {
                            return;
                        }
                        let (width, zoom) = tab.look();
                        if let Some(item) = pane.active_item().cloned() {
                            if let Some(zoom) = zoom {
                                item.set_zoom(zoom, cx);
                            }
                            if let Some(width) = width {
                                pane.set_tab_width(item.entity_id(), Some(px(width)), cx);
                            }
                        }
                    });
                }
                let active = *active;
                pane.update(cx, |pane, cx| {
                    if active < pane.items().len() {
                        pane.activate(active, window, cx);
                    }
                });
                Node::Leaf(pane)
            }
            SavedNode::Split {
                axis,
                sizes,
                children,
            } => {
                let mut restored: Vec<Node<Entity<Pane>>> = children
                    .iter()
                    .map(|child| self.restore_node(child, window, cx))
                    .collect();
                match restored.len() {
                    0 => Node::Leaf(self.create_pane(window, cx)),
                    1 => restored.remove(0),
                    count => {
                        // Trust the saved sizes only if they are sane.
                        let total: f32 = sizes.iter().sum();
                        let usable = sizes.len() == count
                            && sizes.iter().all(|size| size.is_finite() && *size > 0.01)
                            && total > 0.;
                        let sizes = if usable {
                            sizes.iter().map(|size| size / total).collect()
                        } else {
                            vec![1. / count as f32; count]
                        };
                        self.next_split_id += 1;
                        Node::Split {
                            id: self.next_split_id,
                            axis: match axis {
                                SavedAxis::Horizontal => Axis::Horizontal,
                                SavedAxis::Vertical => Axis::Vertical,
                            },
                            children: restored,
                            sizes,
                        }
                    }
                }
            }
        }
    }

    fn observe_pane(pane: &Entity<Pane>, window: &mut Window, cx: &mut Context<Self>) {
        cx.subscribe_in(pane, window, Self::on_pane_event).detach();
    }

    fn create_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<Pane> {
        let pane = cx.new(|cx| Pane::new(window, cx));
        Self::observe_pane(&pane, window, cx);
        pane
    }

    fn panes(&self) -> Vec<Entity<Pane>> {
        self.center.leaves()
    }

    fn set_active_pane(&mut self, pane: &Entity<Pane>, cx: &mut Context<Self>) {
        if self.active_pane != *pane {
            self.active_pane
                .update(cx, |pane, cx| pane.set_active(false, cx));
            self.active_pane = pane.clone();
        }
        pane.update(cx, |pane, cx| pane.set_active(true, cx));
    }

    // ---- periodic upkeep ----------------------------------------------------

    /// Refreshes process names, activity dots and on-disk file changes.
    fn tick(&mut self, cx: &mut Context<Self>) {
        self.ticks += 1;
        if self.ticks % SAVE_EVERY == 0 {
            // A terminal's agent may have opened a pinned chat, or left one.
            self.arrange_pinned_tabs(cx);
            self.save_layout(cx);
            // Tabs come and go, and an agent's chat comes to be known.
            if let Some(panel) = self.summary_panel.clone() {
                let entries = self.summary_entries(cx);
                panel.update(cx, |panel, cx| panel.set_entries(entries, cx));
            }
        }
        let mut any_changed = false;
        for pane in self.panes() {
            let (items, active) = {
                let pane = pane.read(cx);
                (pane.items().to_vec(), pane.active_index())
            };
            let pane_is_active = pane == self.active_pane;
            let mut pane_changed = false;
            for (index, item) in items.iter().enumerate() {
                match item {
                    PaneItem::Terminal(terminal) => {
                        let in_view = self.window_active && pane_is_active && index == active;
                        pane_changed |= terminal.update(cx, |terminal, _| {
                            let process_changed = terminal.refresh_process();
                            let status_changed = terminal.update_status(in_view);
                            process_changed || status_changed
                        });
                    }
                    PaneItem::File(file) => {
                        if index == active {
                            file.update(cx, |file, cx| file.check_for_changes(cx));
                        }
                    }
                    PaneItem::Agent(view) => {
                        let in_view = self.window_active && pane_is_active && index == active;
                        pane_changed |= view.update(cx, |view, _| view.update_status(in_view));
                    }
                }
            }
            if pane_changed {
                any_changed = true;
                pane.update(cx, |_, cx| cx.notify());
            }
        }
        if any_changed {
            // An agent exiting frees its chat to be resumed again.
            self.sync_open_sessions(cx);
            cx.notify();
        }
    }

    // ---- terminals ----------------------------------------------------------

    /// The directory new terminals in `pane` should start in.
    fn default_cwd(&self, pane: &Entity<Pane>, cx: &App) -> PathBuf {
        match pane.read(cx).active_item() {
            Some(PaneItem::Terminal(terminal)) => terminal.read(cx).cwd(),
            Some(PaneItem::Agent(view)) => view.read(cx).cwd(),
            _ => self.root.clone(),
        }
    }

    fn spawn_terminal(
        &mut self,
        pane: &Entity<Pane>,
        options: Option<SpawnOptions>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let options = options.unwrap_or_else(|| SpawnOptions {
            cwd: self.default_cwd(pane, cx),
            command: None,
            label: None,
            agent: None,
            session_id: None,
            workspace_root: self.root.clone(),
        });
        match TerminalView::spawn(options, window, cx) {
            Ok(terminal) => pane.update(cx, |pane, cx| {
                pane.add_item(PaneItem::Terminal(terminal), window, cx)
            }),
            Err(error) => eprintln!("nexus: failed to start terminal: {error:#}"),
        }
    }

    /// Starts a new chat with `agent`, shown as a page.
    fn spawn_agent(
        &mut self,
        pane: &Entity<Pane>,
        agent: Agent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let options = AgentOptions {
            agent,
            cwd: self.root.clone(),
            resume: None,
            title: None,
        };
        self.add_agent_view(pane, options, window, cx);
    }

    /// Adds a tab showing an agent's chat as a page, and focuses it.
    fn add_agent_view(
        &mut self,
        pane: &Entity<Pane>,
        options: AgentOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.new(|cx| AgentView::new(options, window, cx));
        pane.update(cx, |pane, cx| pane.add_item(PaneItem::Agent(view), window, cx));
    }

    /// Shows an agent's chat in a terminal instead of as a page, or as a
    /// page instead of in a terminal, in the same place among the tabs.
    fn switch_view(
        &mut self,
        pane: &Entity<Pane>,
        item: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = pane.read(cx).index_of(item) else {
            return;
        };
        let current = pane.read(cx).items()[index].clone();
        match current {
            PaneItem::Agent(view) => {
                let (agent, cwd, chat, title) = {
                    let view = view.read(cx);
                    (view.agent, view.cwd(), view.session_id.clone(), view.chat_title().map(str::to_owned))
                };
                let options = SpawnOptions {
                    cwd,
                    command: Some(match &chat {
                        Some(chat) => sessions::resume_command(agent, chat),
                        None => agent.command().to_string(),
                    }),
                    label: title,
                    agent: Some(agent),
                    session_id: chat,
                    workspace_root: self.root.clone(),
                };
                match TerminalView::spawn(options, window, cx) {
                    Ok(terminal) => self.replace_tab(pane, item, PaneItem::Terminal(terminal), window, cx),
                    Err(error) => eprintln!("nexus: failed to start terminal: {error:#}"),
                }
            }
            PaneItem::Terminal(terminal) => {
                let Some(agent) = terminal.read(cx).agent else {
                    return;
                };
                let chat = self.running_chats(cx).remove(&item);
                let options = AgentOptions {
                    agent,
                    cwd: terminal.read(cx).cwd(),
                    resume: chat.as_ref().map(|chat| chat.id.clone()),
                    title: chat.map(|chat| chat.title),
                };
                let view = cx.new(|cx| AgentView::new(options, window, cx));
                self.replace_tab(pane, item, PaneItem::Agent(view), window, cx);
            }
            PaneItem::File(_) => {}
        }
    }

    /// Puts `replacement` where tab `item` is, and closes that tab.
    fn replace_tab(
        &mut self,
        pane: &Entity<Pane>,
        item: EntityId,
        replacement: PaneItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        pane.update(cx, |pane, cx| pane.replace_item(item, replacement, window, cx));
        // Every pane learns the new tab is pinned, should it be dragged off.
        self.arrange_pinned_tabs(cx);
        self.sync_open_sessions(cx);
        cx.notify();
    }

    /// Keeps the tabs that show a pinned chat at the left of their pane's
    /// strip.
    fn arrange_pinned_tabs(&mut self, cx: &mut Context<Self>) {
        let pinned = cx.global::<Store>().chat_marks().pinned.clone();
        let tabs: HashSet<EntityId> = if pinned.is_empty() {
            HashSet::new()
        } else {
            self.running_chats(cx)
                .into_iter()
                .filter(|(_, chat)| pinned.contains(&chat.id))
                .map(|(tab, _)| tab)
                .collect()
        };
        self.pinned_chats = pinned;
        for pane in self.panes() {
            pane.update(cx, |pane, cx| pane.set_pinned(tabs.clone(), cx));
        }
    }

    /// Shows a chat in the active pane, resuming it as a page unless it is
    /// already open somewhere, in which case that tab is focused.
    fn open_session(&mut self, session: &Session, window: &mut Window, cx: &mut Context<Self>) {
        for pane in self.panes() {
            let existing = pane.read(cx).index_of_session(&session.id, cx);
            if let Some(index) = existing {
                pane.update(cx, |pane, cx| pane.activate(index, window, cx));
                return;
            }
        }
        let cwd = if session.cwd.is_empty() {
            self.root.clone()
        } else {
            PathBuf::from(&session.cwd)
        };
        let pane = self.active_pane.clone();
        let options = AgentOptions {
            agent: session.agent,
            cwd,
            resume: Some(session.id.clone()),
            title: Some(session.title.clone()),
        };
        self.add_agent_view(&pane, options, window, cx);
        if self.pinned_chats.contains(&session.id) {
            self.arrange_pinned_tabs(cx);
        }
    }

    /// Every terminal in sidebar order, with the pane and tab that hold it.
    fn terminals(&self, cx: &App) -> Vec<(Entity<Pane>, usize, Entity<TerminalView>)> {
        let mut out = Vec::new();
        for pane in self.panes() {
            for (index, item) in pane.read(cx).items().iter().enumerate() {
                if let Some(terminal) = item.as_terminal() {
                    out.push((pane.clone(), index, terminal.clone()));
                }
            }
        }
        out
    }

    /// Every terminal and agent chat in sidebar order, with the pane and
    /// tab that hold it.
    fn sidebar_items(&self, cx: &App) -> Vec<(Entity<Pane>, usize, PaneItem)> {
        let mut out = Vec::new();
        for pane in self.panes() {
            for (index, item) in pane.read(cx).items().iter().enumerate() {
                if !matches!(item, PaneItem::File(_)) {
                    out.push((pane.clone(), index, item.clone()));
                }
            }
        }
        out
    }

    /// Jumps to the nth terminal listed in the sidebar (zero-based).
    fn select_terminal(&mut self, position: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((pane, index, _)) = self.sidebar_items(cx).into_iter().nth(position) {
            pane.update(cx, |pane, cx| pane.activate(index, window, cx));
        }
    }

    // ---- what each tab is about ---------------------------------------------

    /// Every terminal and agent chat, in sidebar order, as the panel of
    /// summaries lists them.
    fn summary_entries(&self, cx: &App) -> Vec<TabEntry> {
        let chats = self.running_chats(cx);
        let sessions = self.sessions.read(cx);
        let current = self
            .active_pane
            .read(cx)
            .active_item()
            .map(PaneItem::entity_id);
        self.sidebar_items(cx)
            .into_iter()
            .filter_map(|(_, _, item)| {
                let id = item.entity_id();
                let chat = chats
                    .get(&id)
                    .and_then(|chat| sessions.session(&chat.id));
                let current = current == Some(id);
                Some(match &item {
                    PaneItem::Terminal(terminal) => {
                        let terminal = terminal.read(cx);
                        TabEntry {
                            item: id,
                            agent: terminal.agent,
                            title: terminal.title(),
                            cwd: terminal.cwd(),
                            process: terminal.process_label(),
                            status: terminal.status(),
                            chat,
                            current,
                        }
                    }
                    PaneItem::Agent(view) => {
                        let view = view.read(cx);
                        TabEntry {
                            item: id,
                            agent: Some(view.agent),
                            title: view.title(),
                            cwd: view.cwd(),
                            process: String::new(),
                            status: view.status(),
                            chat,
                            current,
                        }
                    }
                    PaneItem::File(_) => return None,
                })
            })
            .collect()
    }

    /// Opens the panel saying what each tab is about, or closes it.
    fn toggle_tab_summaries(
        &mut self,
        _: &ShowTabSummaries,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.summary_panel.is_some() {
            self.close_summary_panel(true, window, cx);
            return;
        }
        self.dismiss_item_menu(cx);
        // A chat started moments ago may not be listed yet.
        self.sessions.update(cx, |sessions, cx| sessions.rescan(cx));
        let entries = self.summary_entries(cx);
        let panel = cx.new(|cx| SummaryPanel::new(entries, window, cx));
        cx.subscribe_in(&panel, window, |this, _, event: &SummaryPanelEvent, window, cx| {
            match event {
                SummaryPanelEvent::Show(item) => this.show_item(*item, window, cx),
                SummaryPanelEvent::Dismissed => this.close_summary_panel(true, window, cx),
                SummaryPanelEvent::Left => this.close_summary_panel(false, window, cx),
            }
        })
        .detach();
        window.focus(&panel.focus_handle(cx));
        self.summary_panel = Some(panel);
        cx.notify();
    }

    /// Closes the panel of summaries; `refocus` puts focus back on the tab
    /// that had it, for when the panel still has it.
    fn close_summary_panel(&mut self, refocus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.summary_panel.take().is_some() {
            if refocus {
                self.focus_active_pane(window, cx);
            }
            cx.notify();
        }
    }

    /// Shows the tab holding `item`, closing the panel of summaries.
    fn show_item(&mut self, item: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.panes().into_iter().find_map(|pane| {
            let index = pane.read(cx).index_of(item)?;
            Some((pane, index))
        });
        self.close_summary_panel(found.is_none(), window, cx);
        if let Some((pane, index)) = found {
            pane.update(cx, |pane, cx| pane.activate(index, window, cx));
        }
    }

    fn sync_open_sessions(&mut self, cx: &mut Context<Self>) {
        let mut ids = HashSet::new();
        for pane in self.panes() {
            for item in pane.read(cx).items() {
                let id = match item {
                    PaneItem::Terminal(terminal) => terminal.read(cx).session_id.clone(),
                    PaneItem::Agent(view) => view.read(cx).session_id.clone(),
                    PaneItem::File(_) => None,
                };
                ids.extend(id);
            }
        }
        self.sessions
            .update(cx, |sessions, cx| sessions.set_open_ids(ids, cx));
    }

    // ---- files --------------------------------------------------------------

    /// Picks the pane a newly opened file goes in.
    fn file_target(
        &mut self,
        placement: FilePlacement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Pane> {
        let source = match placement {
            FilePlacement::ActivePane => return self.active_pane.clone(),
            FilePlacement::Beside(source) => source,
        };
        if let Some(pane) = self.file_pane.as_ref().and_then(|pane| pane.upgrade()) {
            if self.center.contains(&pane) {
                return pane;
            }
        }
        if let Some(pane) = self
            .panes()
            .into_iter()
            .find(|pane| pane.read(cx).has_files())
        {
            return pane;
        }
        if source.read(cx).is_empty() {
            return source.clone();
        }
        let pane = self.create_pane(window, cx);
        self.center.split(
            source,
            pane.clone(),
            Direction::Right,
            &mut self.next_split_id,
        );
        pane
    }

    /// A viewer for `path`, with the links in it wired up.
    fn new_file_view(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<FileView> {
        let root = self.root.clone();
        let view = cx.new(|cx| FileView::new(path, &root, line, cx));
        cx.subscribe_in(
            &view,
            window,
            |this, view, event: &FileViewEvent, window, cx| match event {
                FileViewEvent::OpenPath(path) if path.is_dir() => {
                    this.file_tree.update(cx, |tree, cx| tree.reveal(path, cx))
                }
                FileViewEvent::PathMenu(position) => {
                    let path = view.read(cx).path().to_path_buf();
                    this.open_path_menu(*position, path, cx)
                }
                FileViewEvent::OpenPath(path) => {
                    this.open_file(path.clone(), None, FilePlacement::ActivePane, window, cx)
                }
                FileViewEvent::ReviewStep { path, last } => {
                    this.review_step(view.clone(), path.clone(), *last, window, cx)
                }
            },
        )
        .detach();
        view
    }

    pub fn open_file(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        placement: FilePlacement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_file(path, line, placement, window, cx);
    }

    /// Opens a file as [`Self::open_file`] does, and gives back its viewer
    /// when it is shown here: whether it was already open, and so whether
    /// it has a tab of its own now.
    fn show_file(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        placement: FilePlacement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(Entity<FileView>, bool)> {
        let path = links::normalize(&path);
        // What the viewer cannot show goes to the program the system has
        // for it; a program is only pointed at, never run.
        match file_view::opening_for(&path) {
            Opening::Here => {}
            Opening::System => {
                cx.open_with_system(&path);
                return None;
            }
            Opening::Reveal => {
                cx.reveal_path(&path);
                return None;
            }
        }
        if let Some(file) = self.go_to_open_file(&path, window, cx) {
            file.update(cx, |file, cx| file.go_to_line(line, cx));
            return Some((file, true));
        }

        let target = self.file_target(placement, window, cx);
        let view = self.new_file_view(path.clone(), line, window, cx);
        target.update(cx, |pane, cx| {
            pane.add_item(PaneItem::File(view.clone()), window, cx)
        });
        self.file_pane = Some(target.downgrade());
        self.file_tree.update(cx, |tree, cx| tree.reveal(&path, cx));
        cx.notify();
        Some((view, false))
    }

    /// Brings forward the tab already showing `path`, if there is one.
    fn go_to_open_file(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<FileView>> {
        for pane in self.panes() {
            let Some(index) = pane.read(cx).index_of_file(path, cx) else {
                continue;
            };
            let file = pane.update(cx, |pane, cx| {
                pane.activate(index, window, cx);
                match pane.active_item() {
                    Some(PaneItem::File(file)) => Some(file.clone()),
                    _ => None,
                }
            });
            self.file_pane = Some(pane.downgrade());
            self.file_tree.update(cx, |tree, cx| tree.reveal(path, cx));
            return file;
        }
        None
    }

    /// Shows a file a chat changed with the chat's changes marked in it,
    /// at `line` or else at the first change.
    fn review_file(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        chat: WeakEntity<AgentView>,
        source: &Entity<Pane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let placement = FilePlacement::Beside(source);
        let Some((view, was_open)) = self.show_file(path, line, placement, window, cx) else {
            return;
        };
        let start = line.is_none().then_some(ReviewStart::First);
        view.update(cx, |view, cx| view.review(chat, start, !was_open, cx));
    }

    /// Goes on from one file of a chat being looked over to another: to
    /// its tab if it has one, or else in place of a tab opened only to
    /// look over the chat's changes, as Cursor's review moves from file to
    /// file in one place.
    fn review_step(
        &mut self,
        from: Entity<FileView>,
        path: PathBuf,
        last: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = from.read(cx).review_chat() else {
            return;
        };
        let path = links::normalize(&path);
        let start = Some(if last { ReviewStart::Last } else { ReviewStart::First });
        if file_view::opening_for(&path) != Opening::Here {
            return self.open_file(path, None, FilePlacement::ActivePane, window, cx);
        }
        if let Some(file) = self.go_to_open_file(&path, window, cx) {
            file.update(cx, |file, cx| file.review(chat, start, false, cx));
            return;
        }
        let Some(pane) = self
            .panes()
            .into_iter()
            .find(|pane| pane.read(cx).index_of(from.entity_id()).is_some())
        else {
            return;
        };
        let view = self.new_file_view(path.clone(), None, window, cx);
        view.update(cx, |view, cx| view.review(chat, start, true, cx));
        if from.read(cx).reviews_in_own_tab() {
            self.replace_tab(&pane, from.entity_id(), PaneItem::File(view), window, cx);
        } else {
            pane.update(cx, |pane, cx| {
                let index = pane.index_of(from.entity_id()).map_or(0, |index| index + 1);
                pane.insert_item(index, PaneItem::File(view), window, cx);
            });
        }
        self.file_pane = Some(pane.downgrade());
        self.file_tree.update(cx, |tree, cx| tree.reveal(&path, cx));
        cx.notify();
    }

    fn open_link(
        &mut self,
        target: &LinkTarget,
        source: &Entity<Pane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            LinkTarget::Url(url) => cx.open_url(url),
            LinkTarget::File { path, is_dir, .. } if *is_dir => {
                self.sidebar_visible = true;
                self.collapsed[SECTION_FILES] = false;
                self.file_tree.update(cx, |tree, cx| tree.reveal(path, cx));
                cx.notify();
            }
            LinkTarget::File { path, line, .. } => {
                self.open_file(
                    path.clone(),
                    *line,
                    FilePlacement::Beside(source),
                    window,
                    cx,
                )
            }
        }
    }

    // ---- panes --------------------------------------------------------------

    fn on_pane_event(
        &mut self,
        pane: &Entity<Pane>,
        event: &PaneEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PaneEvent::Focused => {
                self.set_active_pane(pane, cx);
                self.reveal_active_file(cx);
                cx.notify();
            }
            PaneEvent::Emptied => self.remove_pane(pane, window, cx),
            PaneEvent::Changed => {
                self.sync_open_sessions(cx);
                if *pane == self.active_pane {
                    self.reveal_active_file(cx);
                }
                cx.notify();
            }
            PaneEvent::Open(target) => self.open_link(target, pane, window, cx),
            PaneEvent::Split(direction) => self.split_pane(pane, *direction, window, cx),
            PaneEvent::ContextMenu {
                position,
                item,
                path,
            } => self.open_item_menu(
                *position,
                pane.clone(),
                *item,
                MenuOrigin::TerminalText,
                path.clone(),
                cx,
            ),
            PaneEvent::TabMenu { position, item } => {
                // A file's tab is about that file.
                let path = pane.read(cx).items().iter().find_map(|tab| match tab {
                    PaneItem::File(file) if file.entity_id() == *item => {
                        Some(file.read(cx).path().to_path_buf())
                    }
                    _ => None,
                });
                self.open_item_menu(
                    *position,
                    pane.clone(),
                    *item,
                    MenuOrigin::TabHeader,
                    path,
                    cx,
                )
            }
            PaneEvent::TabDropped {
                item,
                from,
                placement,
            } => self.move_tab(*item, *from, pane, *placement, window, cx),
            PaneEvent::NewTerminal => {
                self.dismiss_item_menu(cx);
                self.spawn_terminal(pane, None, window, cx)
            }
            PaneEvent::Review { path, line, chat } => {
                self.review_file(path.clone(), *line, chat.clone(), pane, window, cx)
            }
            PaneEvent::NewTabMenu { button } => {
                // A second click on the `+` closes its menu.
                let open = self.item_menu.as_ref().is_some_and(|menu| {
                    menu.origin == MenuOrigin::NewTab && menu.pane == *pane
                });
                if open {
                    self.dismiss_item_menu(cx);
                    return;
                }
                // The menu belongs to the pane rather than one of its tabs.
                let item = pane.entity_id();
                let position = button.bottom_left() + point(px(0.), px(4.));
                self.open_item_menu(position, pane.clone(), item, MenuOrigin::NewTab, None, cx);
                if let Some(menu) = &mut self.item_menu {
                    menu.anchor = Some(*button);
                }
            }
        }
    }

    fn reveal_active_file(&mut self, cx: &mut Context<Self>) {
        let path = match self.active_pane.read(cx).active_item() {
            Some(PaneItem::File(file)) => Some(file.read(cx).path().to_path_buf()),
            _ => None,
        };
        if let Some(path) = path {
            self.file_tree.update(cx, |tree, cx| tree.reveal(&path, cx));
        }
    }

    /// Moves a tab out of the pane it was dragged from and into `target`,
    /// either among its tabs or in a new pane split off one of its sides.
    fn move_tab(
        &mut self,
        item: EntityId,
        from: EntityId,
        target: &Entity<Pane>,
        placement: TabPlacement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self
            .panes()
            .into_iter()
            .find(|pane| pane.entity_id() == from)
        else {
            return;
        };
        let same_pane = source == *target;
        // A width the tab was dragged to goes with it.
        let width = source.read(cx).tab_width(item);
        match placement {
            TabPlacement::Split(direction) => {
                // Splitting a pane's only tab off itself would change nothing.
                if same_pane && source.read(cx).items().len() < 2 {
                    return;
                }
                let Some(moved) = source.update(cx, |pane, cx| pane.take_item(item, window, cx))
                else {
                    return;
                };
                let new_pane = self.create_pane(window, cx);
                let destination = if self.center.split(
                    target,
                    new_pane.clone(),
                    direction,
                    &mut self.next_split_id,
                ) {
                    new_pane
                } else {
                    target.clone()
                };
                destination.update(cx, |pane, cx| {
                    pane.add_item(moved, window, cx);
                    pane.set_tab_width(item, width, cx);
                });
                self.set_active_pane(&destination, cx);
            }
            TabPlacement::Before(_) | TabPlacement::End => {
                if same_pane {
                    return;
                }
                let Some(moved) = source.update(cx, |pane, cx| pane.take_item(item, window, cx))
                else {
                    return;
                };
                let index = match placement {
                    TabPlacement::Before(index) => index,
                    _ => usize::MAX,
                };
                target.update(cx, |pane, cx| {
                    pane.insert_item(index, moved, window, cx);
                    pane.set_tab_width(item, width, cx);
                });
                self.set_active_pane(target, cx);
            }
        }
        self.sync_open_sessions(cx);
        cx.notify();
    }

    /// Opens a new terminal pane beside `pane`, on the given side.
    fn split_pane(
        &mut self,
        pane: &Entity<Pane>,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = self.default_cwd(pane, cx);
        let new_pane = self.create_pane(window, cx);
        if !self
            .center
            .split(pane, new_pane.clone(), direction, &mut self.next_split_id)
        {
            return;
        }
        let options = SpawnOptions {
            cwd,
            command: None,
            label: None,
            agent: None,
            session_id: None,
            workspace_root: self.root.clone(),
        };
        self.spawn_terminal(&new_pane, Some(options), window, cx);
        self.set_active_pane(&new_pane, cx);
        cx.notify();
    }

    // ---- right-click menus ----------------------------------------------------

    fn open_item_menu(
        &mut self,
        position: Point<Pixels>,
        pane: Entity<Pane>,
        item: EntityId,
        origin: MenuOrigin,
        path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let terminal = {
            let pane = pane.read(cx);
            pane.index_of(item)
                .and_then(|index| pane.items()[index].as_terminal().cloned())
        };
        let selection = match (&terminal, origin) {
            (Some(terminal), MenuOrigin::TerminalText) => terminal.read(cx).selected_text(),
            _ => None,
        };
        let page = {
            let pane = pane.read(cx);
            pane.index_of(item)
                .and_then(|index| pane.items()[index].as_agent().cloned())
        };
        let is_page = page.is_some();
        let runs_agent = is_page
            || terminal
                .as_ref()
                .is_some_and(|terminal| terminal.read(cx).agent.is_some());
        let chat = match &page {
            Some(page) => page.read(cx).session_id.clone(),
            None => (runs_agent && origin == MenuOrigin::TabHeader)
                .then(|| self.running_chats(cx).remove(&item))
                .flatten()
                .map(|chat| chat.id),
        };
        self.item_menu = Some(ItemMenu {
            position,
            pane,
            item,
            origin,
            selection,
            runs_agent,
            is_page,
            chat,
            path,
            anchor: None,
        });
        cx.notify();
    }

    /// Opens the menu for a file or folder that is not a tab.
    fn open_path_menu(&mut self, position: Point<Pixels>, path: PathBuf, cx: &mut Context<Self>) {
        // The menu belongs to no tab; its rows only use the path.
        let pane = self.active_pane.clone();
        let item = pane.entity_id();
        self.open_item_menu(position, pane, item, MenuOrigin::Path, Some(path), cx);
    }

    fn dismiss_item_menu(&mut self, cx: &mut Context<Self>) {
        if self.item_menu.take().is_some() {
            cx.notify();
        }
    }

    /// Runs a menu choice against the tab the menu was opened on.
    fn choose_from_item_menu(
        &mut self,
        choice: MenuChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.item_menu.take() else {
            return;
        };
        cx.notify();
        // These still make sense if the pane closed while the menu was open.
        match (choice, &menu.chat) {
            (MenuChoice::Copy, _) => {
                if let Some(text) = menu.selection {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                return;
            }
            (MenuChoice::Reveal, _) => {
                if let Some(path) = &menu.path {
                    // Something that has since gone is shown by the nearest
                    // folder that is still there.
                    let shown = path.ancestors().find(|path| path.exists());
                    cx.reveal_path(shown.unwrap_or(path));
                }
                return;
            }
            (MenuChoice::CopyPath, _) => {
                if let Some(path) = &menu.path {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        path.to_string_lossy().into_owned(),
                    ));
                }
                return;
            }
            (MenuChoice::Bookmark(on), Some(chat)) => {
                cx.update_global::<Store, _>(|store, _| store.set_chat_bookmarked(chat, on));
                return;
            }
            (MenuChoice::Pin(on), Some(chat)) => {
                cx.update_global::<Store, _>(|store, _| store.set_chat_pinned(chat, on));
                return;
            }
            (MenuChoice::BookmarkAndClose, Some(chat)) => {
                cx.update_global::<Store, _>(|store, _| store.set_chat_bookmarked(chat, true));
            }
            _ => {}
        }
        if !self.center.contains(&menu.pane) {
            return;
        }
        let close = match choice {
            MenuChoice::Split(direction) => {
                self.split_pane(&menu.pane, direction, window, cx);
                false
            }
            MenuChoice::NewTab(Some(agent)) => {
                self.spawn_agent(&menu.pane, agent, window, cx);
                false
            }
            MenuChoice::NewTab(None) => {
                self.spawn_terminal(&menu.pane, None, window, cx);
                false
            }
            MenuChoice::SwitchView => {
                self.switch_view(&menu.pane, menu.item, window, cx);
                false
            }
            MenuChoice::Close => true,
            // Without a chat to bookmark, leave the tab open.
            MenuChoice::BookmarkAndClose => menu.chat.is_some(),
            _ => false,
        };
        if close {
            menu.pane.update(cx, |pane, cx| {
                if let Some(index) = pane.index_of(menu.item) {
                    pane.close_item(index, window, cx);
                }
            });
        }
    }

    fn render_item_menu(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let menu = self.item_menu.as_ref()?;
        // A row with no choice is shown dimmed and does nothing, so the rows
        // around it keep their places.
        let row = |id: &'static str,
                   glyph: &'static str,
                   label: &'static str,
                   choice: Option<MenuChoice>| {
            // An agent's row has the agent's color, as its tabs do.
            let tint = match choice {
                Some(MenuChoice::NewTab(Some(agent))) => terminal_glyph(Some(agent)).1,
                _ => theme::text_muted(),
            };
            let row = div()
                .id(id)
                .h(px(26.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(5.));
            match choice {
                Some(choice) => row
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::bg_active()))
                    .child(icon(glyph, px(13.), tint))
                    .child(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_from_item_menu(choice, window, cx)
                    })),
                None => row
                    .text_color(theme::text_faint())
                    .child(icon(glyph, px(13.), theme::text_faint()))
                    .child(label),
            }
            .into_any_element()
        };
        let separator = || {
            div()
                .h(px(1.))
                .my(px(4.))
                .mx(px(4.))
                .bg(theme::border())
                .into_any_element()
        };
        let splits = || {
            [
                ("menu-split-up", "arrow-up", "Split Up", Direction::Up),
                (
                    "menu-split-right",
                    "arrow-right",
                    "Split Right",
                    Direction::Right,
                ),
                (
                    "menu-split-down",
                    "arrow-down",
                    "Split Down",
                    Direction::Down,
                ),
                (
                    "menu-split-left",
                    "arrow-left",
                    "Split Left",
                    Direction::Left,
                ),
            ]
            .map(|(id, glyph, label, direction)| {
                row(id, glyph, label, Some(MenuChoice::Split(direction)))
            })
        };
        let close = || row("menu-close", "close", "Close", Some(MenuChoice::Close));
        // What can be done with the menu's file or folder.
        let path_rows = || {
            [
                row(
                    "menu-reveal",
                    "folder-open",
                    crate::platform::reveal_label(),
                    Some(MenuChoice::Reveal),
                ),
                row("menu-copy-path", "copy", "Copy Path", Some(MenuChoice::CopyPath)),
            ]
        };

        let mut rows: Vec<AnyElement> = Vec::new();
        if menu.path.is_some() {
            rows.extend(path_rows());
            if menu.origin != MenuOrigin::Path {
                rows.push(separator());
            }
        }
        match menu.origin {
            MenuOrigin::Path => {}
            MenuOrigin::NewTab => rows.extend([
                row(
                    "menu-new-claude",
                    "sparkle",
                    "Claude Code",
                    Some(MenuChoice::NewTab(Some(Agent::Claude))),
                ),
                row(
                    "menu-new-codex",
                    "sparkle",
                    "Codex",
                    Some(MenuChoice::NewTab(Some(Agent::Codex))),
                ),
                row(
                    "menu-new-terminal",
                    "terminal",
                    "Terminal",
                    Some(MenuChoice::NewTab(None)),
                ),
            ]),
            MenuOrigin::TerminalText => {
                let copy = menu.selection.is_some().then_some(MenuChoice::Copy);
                rows.push(row("menu-copy", "copy", "Copy", copy));
                rows.push(separator());
                rows.extend(splits());
                rows.push(separator());
                rows.push(close());
            }
            MenuOrigin::SidebarRow => {
                rows.extend(splits());
                rows.push(separator());
                rows.push(close());
            }
            MenuOrigin::TabHeader => {
                // An agent's chat can be marked; until the agent has said
                // which chat it is, the rows are there but dimmed.
                let marks = cx.global::<Store>().chat_marks();
                let chat = menu.chat.as_deref();
                let bookmarked = chat.is_some_and(|chat| marks.bookmarked.contains(chat));
                let pinned = chat.is_some_and(|chat| marks.pinned.contains(chat));
                if menu.runs_agent {
                    rows.push(if bookmarked {
                        row(
                            "menu-bookmark",
                            "bookmark-filled",
                            "Remove Bookmark",
                            Some(MenuChoice::Bookmark(false)),
                        )
                    } else {
                        row(
                            "menu-bookmark",
                            "bookmark",
                            "Bookmark",
                            chat.map(|_| MenuChoice::Bookmark(true)),
                        )
                    });
                    rows.push(if pinned {
                        row(
                            "menu-pin",
                            "pin-filled",
                            "Unpin",
                            Some(MenuChoice::Pin(false)),
                        )
                    } else {
                        row("menu-pin", "pin", "Pin", chat.map(|_| MenuChoice::Pin(true)))
                    });
                    rows.push(separator());
                    rows.push(if menu.is_page {
                        row(
                            "menu-switch-view",
                            "terminal",
                            "Open in Terminal",
                            Some(MenuChoice::SwitchView),
                        )
                    } else {
                        row(
                            "menu-switch-view",
                            "chat",
                            "Open as Chat",
                            Some(MenuChoice::SwitchView),
                        )
                    });
                    rows.push(separator());
                }
                rows.push(close());
                if menu.runs_agent && !bookmarked {
                    rows.push(row(
                        "menu-bookmark-close",
                        "bookmark",
                        "Bookmark and Close",
                        chat.map(|_| MenuChoice::BookmarkAndClose),
                    ));
                }
            }
        }
        Some(
            deferred(
                anchored()
                    .position(menu.position)
                    .snap_to_window_with_margin(px(8.))
                    .child(
                        div()
                            .id("item-menu")
                            .occlude()
                            .w(px(180.))
                            .p(px(4.))
                            .flex()
                            .flex_col()
                            .bg(theme::bg_sidebar())
                            .border_1()
                            .border_color(theme::border_strong())
                            .rounded(px(8.))
                            .shadow_lg()
                            .text_color(theme::text())
                            .on_mouse_down_out(cx.listener(
                                |this, event: &MouseDownEvent, _, cx| {
                                    // The button the menu came from closes
                                    // it with its own click.
                                    let on_anchor = this
                                        .item_menu
                                        .as_ref()
                                        .and_then(|menu| menu.anchor)
                                        .is_some_and(|button| button.contains(&event.position));
                                    if !on_anchor {
                                        this.dismiss_item_menu(cx);
                                    }
                                },
                            ))
                            .children(rows),
                    ),
            )
            .with_priority(1),
        )
    }

    fn remove_pane(&mut self, pane: &Entity<Pane>, window: &mut Window, cx: &mut Context<Self>) {
        let panes = self.panes();
        let Some(position) = panes.iter().position(|candidate| candidate == pane) else {
            return;
        };
        if !self.center.remove(pane) {
            // The last pane stays open, showing its empty state.
            pane.read(cx).focus_active(window, cx);
            cx.notify();
            return;
        }
        if self.active_pane == *pane {
            let remaining = self.panes();
            let next = remaining[position.min(remaining.len() - 1)].clone();
            self.set_active_pane(&next, cx);
        }
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    fn focus_active_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_pane.read(cx).focus_active(window, cx);
    }

    /// Coming back to a window whose active tab is a chat puts the cursor in
    /// its message box, so typing goes straight to the agent. Focus somewhere
    /// else, such as the sidebar or another pane, is left where it was.
    fn focus_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.active_pane.read(cx);
        let Some(PaneItem::Agent(agent)) = pane.active_item() else {
            return;
        };
        let elsewhere = window.focused(cx).is_some()
            && !pane.focus_handle(cx).contains_focused(window, cx);
        if !elsewhere {
            window.focus(&agent.focus_handle(cx));
        }
    }

    fn cycle_pane(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let panes = self.panes();
        let Some(position) = panes.iter().position(|pane| *pane == self.active_pane) else {
            return;
        };
        let next = (position as isize + delta).rem_euclid(panes.len() as isize) as usize;
        let next = panes[next].clone();
        self.set_active_pane(&next, cx);
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    // ---- workspace folder ---------------------------------------------------

    /// Asks for a folder and opens it as a workspace in its own window.
    fn open_folder(&mut self, _: &OpenFolder, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = cx.update(|_, cx| windows::open_workspace_window(&path, cx));
                }
            }
        })
        .detach();
    }

    // ---- sidebar ------------------------------------------------------------

    fn toggle_section(&mut self, section: usize, cx: &mut Context<Self>) {
        self.collapsed[section] = !self.collapsed[section];
        cx.notify();
    }

    fn render_section_header(
        &self,
        section: usize,
        title: &'static str,
        detail: SharedString,
        actions: Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let chevron = if self.collapsed[section] {
            "chevron-right"
        } else {
            "chevron-down"
        };
        div()
            .id(("section", section))
            .h(px(SECTION_HEADER))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.))
            .pl(px(8.))
            .pr(px(4.))
            .when(section > 0, |header| {
                header.border_t_1().border_color(theme::border())
            })
            .cursor_pointer()
            .child(icon(chevron, px(11.), theme::text_faint()))
            .child(
                div()
                    .flex_none()
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_muted())
                    .child(title),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(10.5))
                    .text_color(theme::text_faint())
                    .child(detail),
            )
            .children(actions)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_section(section, cx)))
    }

    fn render_terminal_rows(&self, cx: &mut Context<Self>) -> (usize, Vec<AnyElement>) {
        let mut rows = Vec::new();
        for pane in self.panes() {
            let pane_ref = pane.read(cx);
            let pane_is_active = pane == self.active_pane;
            for (index, item) in pane_ref.items().iter().enumerate() {
                // Chat pages are numbered apart from terminals, so their
                // rows get ids of their own.
                let (row_kind, row_id, agent, title, process, status) = match item {
                    PaneItem::Terminal(terminal) => {
                        let terminal = terminal.read(cx);
                        (
                            "terminal",
                            terminal.id,
                            terminal.agent,
                            terminal.title(),
                            terminal.process_label(),
                            terminal.status(),
                        )
                    }
                    PaneItem::Agent(view) => {
                        let view = view.read(cx);
                        (
                            "agent",
                            view.id,
                            Some(view.agent),
                            view.title(),
                            view.agent.command().to_string(),
                            view.status(),
                        )
                    }
                    PaneItem::File(_) => continue,
                };
                let selected = pane_is_active && index == pane_ref.active_index();
                let (glyph, glyph_color) = terminal_glyph(agent);
                let title: SharedString = title.into();
                let process: SharedString = process.into();
                let status = status_color(status);
                let activate_pane = pane.clone();
                let close_pane = pane.clone();
                let menu_pane = pane.clone();
                let terminal_id = item.entity_id();

                rows.push(
                    div()
                        .id((SharedString::from(format!("{row_kind}-row")), row_id))
                        .group("terminal-row")
                        .h(px(26.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .pl(px(12.))
                        .pr(px(6.))
                        .cursor_pointer()
                        .when(selected, |row| row.bg(theme::bg_active()))
                        .hover(|style| style.bg(theme::bg_hover()))
                        .child(icon(glyph, px(13.), glyph_color))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(if selected {
                                    theme::text()
                                } else {
                                    theme::text_muted()
                                })
                                .child(title),
                        )
                        .when_some(status, |row, color| {
                            row.child(div().flex_none().size(px(7.)).rounded_full().bg(color))
                        })
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(10.5))
                                .text_color(theme::text_faint())
                                .group_hover("terminal-row", |style| style.invisible())
                                .child(process),
                        )
                        .child(
                            div()
                                .id((SharedString::from(format!("{row_kind}-close")), row_id))
                                .absolute()
                                .right(px(6.))
                                .size(px(18.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.))
                                .invisible()
                                .group_hover("terminal-row", |style| style.visible())
                                .hover(|style| style.bg(theme::bg_active()))
                                .child(icon("close", px(11.), theme::text_muted()))
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    close_pane
                                        .update(cx, |pane, cx| pane.close_item(index, window, cx));
                                }),
                        )
                        .relative()
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                this.open_item_menu(
                                    event.position,
                                    menu_pane.clone(),
                                    terminal_id,
                                    MenuOrigin::SidebarRow,
                                    None,
                                    cx,
                                )
                            }),
                        )
                        .on_click(move |_, window, cx| {
                            activate_pane.update(cx, |pane, cx| pane.activate(index, window, cx));
                        })
                        .into_any_element(),
                );
            }
        }
        (rows.len(), rows)
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (terminal_count, terminal_rows) = self.render_terminal_rows(cx);
        let (shown, total) = self.sessions.read(cx).counts();
        let chat_detail: SharedString = if shown == total {
            format!("{total}").into()
        } else {
            format!("{shown} of {total}").into()
        };
        let root_name: SharedString = self
            .root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.root.to_string_lossy().into_owned())
            .into();

        let terminal_actions = vec![icon_button("sidebar-new-terminal", "plus")
            .size(px(20.))
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                let pane = this.active_pane.clone();
                this.spawn_terminal(&pane, None, window, cx);
            }))
            .into_any_element()];
        let file_actions = vec![icon_button("sidebar-open-folder", "folder-open")
            .size(px(20.))
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.open_folder(&OpenFolder, window, cx);
            }))
            .into_any_element()];
        let chat_actions = vec![icon_button("sidebar-rescan", "refresh")
            .size(px(20.))
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.sessions.update(cx, |sessions, cx| sessions.rescan(cx));
            }))
            .into_any_element()];

        let files_open = !self.collapsed[SECTION_FILES];
        let chats_open = !self.collapsed[SECTION_CHATS];

        div()
            .relative()
            .w(self.sidebar_width)
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(theme::bg_sidebar())
            .border_r_1()
            .border_color(theme::border())
            .child(self.render_section_header(
                SECTION_TERMINALS,
                "TERMINALS",
                format!("{terminal_count}").into(),
                terminal_actions,
                cx,
            ))
            .when(!self.collapsed[SECTION_TERMINALS], |sidebar| {
                sidebar.child(
                    div()
                        .id("terminal-rows")
                        .flex_none()
                        .max_h(px(236.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .pb(px(4.))
                        .children(terminal_rows),
                )
            })
            .child(
                // Files and Chats divide whatever height the terminals leave.
                div()
                    .id("sidebar-sections")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(self.render_section_header(
                        SECTION_FILES,
                        "FILES",
                        root_name,
                        file_actions,
                        cx,
                    ))
                    .when(files_open, |sections| {
                        sections.child(
                            section_body(if chats_open { self.files_share } else { 1. })
                                .child(self.file_tree.clone()),
                        )
                    })
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .child(self.render_section_header(
                                SECTION_CHATS,
                                "CHATS",
                                chat_detail,
                                chat_actions,
                                cx,
                            ))
                            // With both lists showing, the line between them drags.
                            .when(files_open && chats_open, |header| {
                                header.child(
                                    div()
                                        .id("section-resize")
                                        .absolute()
                                        .left_0()
                                        .right_0()
                                        .top(px(-4.))
                                        .h(px(7.))
                                        // Keeps the header under it from taking
                                        // the press as a click to collapse.
                                        .occlude()
                                        .cursor_row_resize()
                                        .on_drag(SectionDrag, |_, _, _, cx| cx.new(|_| EmptyView)),
                                )
                            }),
                    )
                    .when(chats_open, |sections| {
                        sections.child(
                            section_body(if files_open { 1. - self.files_share } else { 1. })
                                .child(self.sessions.clone()),
                        )
                    })
                    .on_drag_move::<SectionDrag>(cx.listener(
                        |this, event: &DragMoveEvent<SectionDrag>, _, cx| {
                            // The two headers keep their height; the lists share the rest.
                            let top = event.bounds.top() + px(SECTION_HEADER);
                            let extent = f32::from(event.bounds.size.height) - SECTION_HEADER * 2.;
                            let offset = f32::from(event.event.position.y - top);
                            let Some(share) = boundary_share(offset, extent, SECTION_MIN) else {
                                return;
                            };
                            if share != this.files_share {
                                this.files_share = share;
                                cx.notify();
                            }
                        },
                    )),
            )
            .child(
                div()
                    .id("sidebar-resize")
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(-3.))
                    .w(px(7.))
                    .cursor_col_resize()
                    .on_drag(SidebarDrag, |_, _, _, cx| cx.new(|_| EmptyView)),
            )
    }

    // ---- title bar and panes ------------------------------------------------

    fn render_launch_button(
        &self,
        id: &'static str,
        glyph: &'static str,
        color: gpui::Rgba,
        label: &'static str,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .occlude()
            .h(px(24.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(5.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme::border())
            .text_size(px(11.5))
            .text_color(theme::text_muted())
            .cursor_pointer()
            .hover(|style| {
                style
                    .bg(theme::bg_hover())
                    .border_color(theme::border_strong())
                    .text_color(theme::text())
            })
            .child(icon(glyph, px(12.), color))
            .child(label)
    }

    fn render_titlebar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        // Leave room for the traffic lights unless the window is full screen.
        let leading = if window.is_fullscreen() || chrome::CUSTOM {
            10.
        } else {
            80.
        };
        let root_path: SharedString = display_path(&self.root).into();
        div()
            .id("titlebar")
            .h(theme::TITLEBAR_HEIGHT)
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .pl(px(leading))
            .when(!chrome::CUSTOM, |bar| bar.pr(px(10.)))
            .bg(theme::bg_titlebar())
            .border_b_1()
            .border_color(theme::border())
            .on_click(|event, window, _| {
                if event.click_count() == 2 {
                    window.titlebar_double_click();
                }
            })
            // Windows moves the window by the bar; everything on it that
            // takes clicks occludes it.
            .when(chrome::CUSTOM, |bar| {
                bar.window_control_area(WindowControlArea::Drag)
                    .child(self.app_menu.clone())
            })
            .child(icon_button("toggle-sidebar", "sidebar").occlude().on_click(
                cx.listener(|this, _, window, cx| this.toggle_sidebar(&ToggleSidebar, window, cx)),
            ))
            .child(
                div()
                    .id("titlebar-root")
                    .occlude()
                    .min_w_0()
                    .truncate()
                    .text_color(theme::text_muted())
                    .cursor_pointer()
                    .hover(|style| style.text_color(theme::text()))
                    .child(root_path)
                    // The workspace name leads back to the home view.
                    .on_click(|_, _, cx| {
                        cx.stop_propagation();
                        cx.defer(windows::open_home_window);
                    }),
            )
            .child(div().flex_1())
            .child(self.update_badge.clone())
            .child(
                self.render_launch_button("launch-claude", "sparkle", theme::claude(), "Claude")
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        let pane = this.active_pane.clone();
                        this.spawn_agent(&pane, Agent::Claude, window, cx);
                    })),
            )
            .child(
                self.render_launch_button("launch-codex", "sparkle", theme::codex(), "Codex")
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        let pane = this.active_pane.clone();
                        this.spawn_agent(&pane, Agent::Codex, window, cx);
                    })),
            )
            .child(
                self.render_launch_button(
                    "launch-terminal",
                    "terminal",
                    theme::text_muted(),
                    "Terminal",
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    this.new_terminal(&NewTerminal, window, cx);
                })),
            )
            .child(self.theme_picker.clone())
            .when(chrome::CUSTOM, |bar| {
                bar.child(chrome::caption_buttons(window))
            })
    }

    fn render_divider(
        &self,
        split_id: usize,
        index: usize,
        axis: Axis,
    ) -> impl IntoElement + use<> {
        let handle = div()
            .id(("split-handle", split_id * 64 + index))
            .absolute()
            .on_drag(SplitDrag { split_id, index }, |_, _, _, cx| {
                cx.new(|_| EmptyView)
            });
        let line = div().relative().flex_none().bg(theme::border());
        match axis {
            Axis::Horizontal => line.w(px(1.)).h_full().child(
                handle
                    .top_0()
                    .bottom_0()
                    .left(px(-3.))
                    .w(px(7.))
                    .cursor_col_resize(),
            ),
            Axis::Vertical => line.h(px(1.)).w_full().child(
                handle
                    .left_0()
                    .right_0()
                    .top(px(-3.))
                    .h(px(7.))
                    .cursor_row_resize(),
            ),
        }
    }

    fn render_node(&self, node: &Node<Entity<Pane>>, cx: &mut Context<Self>) -> AnyElement {
        match node {
            Node::Leaf(pane) => pane.clone().into_any_element(),
            Node::Split {
                id,
                axis,
                children,
                sizes,
            } => {
                let split_id = *id;
                let axis = *axis;
                let mut container = div().id(("split", split_id)).size_full().flex();
                if axis == Axis::Vertical {
                    container = container.flex_col();
                }
                for (index, child) in children.iter().enumerate() {
                    if index > 0 {
                        container = container.child(self.render_divider(split_id, index - 1, axis));
                    }
                    let cell = div()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .child(self.render_node(child, cx));
                    container = container.child(match axis {
                        Axis::Horizontal => cell.h_full().w(relative(sizes[index])),
                        Axis::Vertical => cell.w_full().h(relative(sizes[index])),
                    });
                }
                container
                    .on_drag_move::<SplitDrag>(cx.listener(
                        move |this, event: &DragMoveEvent<SplitDrag>, _, cx| {
                            let drag = event.drag(cx);
                            if drag.split_id != split_id {
                                return;
                            }
                            let index = drag.index;
                            let bounds = event.bounds;
                            let position = event.event.position;
                            let fraction = match axis {
                                Axis::Horizontal => {
                                    (position.x - bounds.left()) / bounds.size.width
                                }
                                Axis::Vertical => (position.y - bounds.top()) / bounds.size.height,
                            };
                            if this.center.resize(split_id, index, fraction) {
                                cx.notify();
                            }
                        },
                    ))
                    .into_any_element()
            }
        }
    }

    // ---- actions ------------------------------------------------------------

    fn new_terminal(&mut self, _: &NewTerminal, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.active_pane.clone();
        self.spawn_terminal(&pane, None, window, cx);
    }

    fn new_claude(&mut self, _: &NewClaude, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.active_pane.clone();
        self.spawn_agent(&pane, Agent::Claude, window, cx);
    }

    fn new_codex(&mut self, _: &NewCodex, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.active_pane.clone();
        self.spawn_agent(&pane, Agent::Codex, window, cx);
    }

    /// Zooms the tab that is showing in the focused pane.
    fn zoom(&mut self, change: ZoomChange, cx: &mut Context<Self>) {
        self.active_pane
            .update(cx, |pane, cx| pane.zoom_active(change, cx));
    }

    /// `⌘F` searches whatever the active pane is showing.
    fn find(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_pane.read(cx).active_item().cloned() {
            Some(PaneItem::Terminal(terminal)) => {
                terminal.update(cx, |terminal, cx| terminal.open_find(window, cx))
            }
            Some(PaneItem::File(file)) => file.update(cx, |file, cx| file.open_find(window, cx)),
            Some(PaneItem::Agent(_)) => {}
            // Nothing open to search in: search the folder's files instead.
            None => self.search_files(&SearchFiles, window, cx),
        }
    }

    /// `⌘G` and `⌘⇧G` repeat the search without going back to the bar.
    fn find_again(&mut self, onward: bool, cx: &mut Context<Self>) {
        match self.active_pane.read(cx).active_item().cloned() {
            // In a terminal, onward is up: toward older output.
            Some(PaneItem::Terminal(terminal)) => {
                terminal.update(cx, |terminal, cx| terminal.find_step(!onward, cx))
            }
            Some(PaneItem::File(file)) => file.update(cx, |file, cx| file.find_step(onward, cx)),
            Some(PaneItem::Agent(_)) | None => {}
        }
    }

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.active_pane.clone();
        if pane.read(cx).is_empty() {
            self.remove_pane(&pane, window, cx);
        } else {
            pane.update(cx, |pane, cx| pane.close_active(window, cx));
        }
    }

    fn split_right(&mut self, _: &SplitRight, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.active_pane.clone();
        self.split_pane(&pane, Direction::Right, window, cx);
    }

    fn split_down(&mut self, _: &SplitDown, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.active_pane.clone();
        self.split_pane(&pane, Direction::Down, window, cx);
    }

    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        self.active_pane
            .update(cx, |pane, cx| pane.cycle(1, window, cx));
    }

    fn prev_tab(&mut self, _: &PrevTab, window: &mut Window, cx: &mut Context<Self>) {
        self.active_pane
            .update(cx, |pane, cx| pane.cycle(-1, window, cx));
    }

    fn next_pane(&mut self, _: &NextPane, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_pane(1, window, cx);
    }

    fn prev_pane(&mut self, _: &PrevPane, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_pane(-1, window, cx);
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        if !self.sidebar_visible {
            self.focus_active_pane(window, cx);
        }
        cx.notify();
    }

    fn search_files(&mut self, _: &SearchFiles, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visible = true;
        self.collapsed[SECTION_FILES] = false;
        window.focus(&self.file_tree.focus_handle(cx));
        cx.notify();
    }

    fn search_chats(&mut self, _: &SearchChats, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visible = true;
        self.collapsed[SECTION_CHATS] = false;
        window.focus(&self.sessions.focus_handle(cx));
        cx.notify();
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let center = self.render_node(&self.center, cx);
        div()
            .id("workspace")
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg_app())
            .text_color(theme::text())
            .text_size(theme::UI_TEXT_SIZE)
            .font_family(theme::UI_FONT)
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            // Any key dismisses the terminal menu; Escape does only that.
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if this.item_menu.is_some() {
                    this.dismiss_item_menu(cx);
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                    }
                }
            }))
            .on_action(cx.listener(Self::new_terminal))
            .on_action(cx.listener(Self::new_claude))
            .on_action(cx.listener(Self::new_codex))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom(ZoomChange::In, cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom(ZoomChange::Out, cx)))
            .on_action(cx.listener(|this, _: &ResetZoom, _, cx| this.zoom(ZoomChange::Reset, cx)))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::find))
            .on_action(cx.listener(|this, _: &FindNext, _, cx| this.find_again(true, cx)))
            .on_action(cx.listener(|this, _: &FindPrevious, _, cx| this.find_again(false, cx)))
            .on_action(cx.listener(Self::split_right))
            .on_action(cx.listener(Self::split_down))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::prev_tab))
            .on_action(cx.listener(Self::next_pane))
            .on_action(cx.listener(Self::prev_pane))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::search_chats))
            .on_action(cx.listener(Self::search_files))
            .on_action(cx.listener(Self::toggle_tab_summaries))
            .on_action(cx.listener(Self::open_folder))
            .on_action(cx.listener(|this, _: &SelectTerminal1, window, cx| {
                this.select_terminal(0, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTerminal2, window, cx| {
                this.select_terminal(1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTerminal3, window, cx| {
                this.select_terminal(2, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTerminal4, window, cx| {
                this.select_terminal(3, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTerminal5, window, cx| {
                this.select_terminal(4, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTerminal6, window, cx| {
                this.select_terminal(5, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTerminal7, window, cx| {
                this.select_terminal(6, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTerminal8, window, cx| {
                this.select_terminal(7, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTerminal9, window, cx| {
                this.select_terminal(8, window, cx)
            }))
            .on_drag_move::<SidebarDrag>(cx.listener(
                |this, event: &DragMoveEvent<SidebarDrag>, _, cx| {
                    let width = f32::from(event.event.position.x - event.bounds.left());
                    let width = px(width.clamp(SIDEBAR_MIN, SIDEBAR_MAX));
                    if width != this.sidebar_width {
                        this.sidebar_width = width;
                        cx.notify();
                    }
                },
            ))
            .child(self.render_titlebar(window, cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(self.sidebar_visible, |body| {
                        body.child(self.render_sidebar(cx))
                    })
                    .child(div().flex_1().min_w_0().h_full().child(center))
                    // Over the sidebar and panes, below the title bar.
                    .children(self.summary_panel.clone()),
            )
            .children(self.render_item_menu(cx))
    }
}

/// The scrolling part of a sidebar section, given `share` of the height the
/// open sections divide.
fn section_body(share: f32) -> gpui::Div {
    let mut body = div().flex_1().min_h_0().overflow_hidden();
    // Scaled up so the shares always claim all of the spare height.
    body.style().flex_grow = Some(share * 100.);
    body
}

fn window_title(root: &Path) -> String {
    match root.file_name() {
        Some(name) => format!("{} — Nexus", name.to_string_lossy()),
        None => "Nexus".to_string(),
    }
}
