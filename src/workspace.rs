//! The window's root view: title bar, sidebar (terminals, files, chats),
//! the tiled panes, and the file viewer beside them.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{
    actions, anchored, deferred, div, point, prelude::*, relative, AnyElement, App, Axis,
    Bounds, ClipboardItem, Context,
    DragMoveEvent, EmptyView, Entity, EntityId, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    MouseButton, MouseDownEvent, PathPromptOptions, Pixels, Point, SharedString, Task, WeakEntity,
    Window, WindowControlArea,
};

use crate::agent::attachments::Quote;
use crate::agent::view::TextTip;
use crate::agent::{AgentOptions, AgentView};
use crate::app_state::{Place, SavedAxis, SavedChat, SavedLayout, SavedNode, SavedTab, Store};
use crate::assets::icon;
use crate::chrome::{self, AppMenu};
use crate::file_tree::{FileTree, FileTreeEvent};
use crate::file_view::{self, FileView, FileViewEvent, Opening, ReviewStart};
use crate::find::{Find, FindNext, FindPrevious};
use crate::git_panel::{GitPanel, GitPanelEvent};
use crate::home::display_path;
use crate::layout::{boundary_share, drag_stack_line, stack_line_moves, Direction, Node};
use crate::links::{self, LinkTarget, MenuLink};
use crate::pane::{
    icon_button, is_normal_zoom, status_color, terminal_glyph, Pane, PaneEvent, PaneItem,
    TabPlacement, ZoomChange,
};
use crate::quick_open::{QuickOpen, QuickOpenEvent};
use crate::scale::{self, px};
use crate::session_list::{SessionList, SessionListEvent};
use crate::sessions::{self, Agent, Session};
use crate::ssh::SshTarget;
use crate::summary_panel::{PaneEntry, SummaryPanel, SummaryPanelEvent, TabEntry};
use crate::tab_summary::Summaries;
use crate::terminal::{shell, SpawnOptions, Status, TerminalEvent, TerminalView};
use crate::theme;
use crate::theme_picker::ThemePicker;
use crate::undo_close::{self, UndoClose};
use crate::update::UpdateBadge;
use crate::web_view;
use crate::windows;

actions!(
    nexus,
    [
        NewTerminal,
        NewChat,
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
        ShowGit,
        GoToFile,
        GoToLine,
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
        ZoomTabIn,
        ZoomTabOut,
        ResetTabZoom,
        AddToChat,
    ]
);

const TICK: Duration = Duration::from_millis(700);
/// How long a tab closed by hand keeps running out of sight, so that `⌘Z`
/// brings it back just as it was. After that it ends, and `⌘Z` starts it
/// again the way a window's layout is restored.
const CLOSED_LIVE_FOR: Duration = Duration::from_secs(10);
/// How many closed tabs a window keeps for `⌘Z`.
const CLOSED_KEPT: usize = 20;
/// Save the layout every this many ticks (about two seconds).
const SAVE_EVERY: usize = 3;
/// How many ticks apart the window's chats are checked for a summary
/// gone stale (about every five seconds).
const FRESHEN_EVERY: usize = 7;
const SIDEBAR_MIN: f32 = 190.;
const SIDEBAR_MAX: f32 = 620.;
const SECTION_HEADER: f32 = 28.;
/// Shortest the file tree or the chat list may be dragged to.
const SECTION_MIN: f32 = 72.;
/// The share of the width beside the sidebar the file viewer takes until
/// its edge is dragged.
const VIEWER_SHARE: f32 = 1. / 3.;
/// Narrowest the file viewer, or the panes beside it, may be dragged to.
const VIEWER_MIN: f32 = 220.;

const SECTION_TERMINALS: usize = 0;
const SECTION_FILES: usize = 1;
const SECTION_CHATS: usize = 2;
/// Last, though it shows between Files and Chats: layouts saved before it
/// have only the first three.
const SECTION_GIT: usize = 3;
/// The sections that divide the height the terminals leave, top to bottom.
const STACK: [usize; 3] = [SECTION_FILES, SECTION_GIT, SECTION_CHATS];
/// How many ticks apart the Git section reads the repository again while
/// it is open (about every two seconds), and while only its header shows.
const GIT_EVERY: usize = 3;
const GIT_FOLDED_EVERY: usize = 15;

#[derive(Clone, Copy)]
enum MenuChoice {
    Copy,
    /// Show the menu's file or folder in the system's file manager.
    Reveal,
    CopyDestination,
    OpenInChrome,
    Split(Direction),
    Close,
    /// Bookmark the tab's chat, or take the bookmark off.
    Bookmark(bool),
    /// Pin the tab's chat to the top of the chat list, or unpin it.
    Pin(bool),
    BookmarkAndClose,
    /// Open a new tab in the menu's pane: a chat, or a terminal.
    NewChat,
    NewTerminal,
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
    /// A link in text, a sidebar file, or the path above an open file.
    Link,
    /// A pane's `+`, Shift-clicked: what to run in a new tab.
    NewTab,
}

/// Drag payload for the divider between two panes.
struct SplitDrag {
    split_id: usize,
    index: usize,
}

/// Drag payload for the sidebar's right edge.
struct SidebarDrag;

/// Drag payload for the line over a header between the file tree, the
/// Git section and the chat list: the header's place among them.
struct SectionDrag {
    line: usize,
}

/// Drag payload for the file viewer's right edge.
struct ViewerDrag;

pub struct Workspace {
    /// What the window is on, and is remembered by.
    place: Place,
    /// The folder it works in. A window on another machine has none of its
    /// own: its connections are made from the home folder.
    root: PathBuf,
    focus_handle: FocusHandle,
    file_tree: Entity<FileTree>,
    sessions: Entity<SessionList>,
    /// The sidebar's Git section: the changes and the commit box.
    git_panel: Entity<GitPanel>,
    center: Node<Entity<Pane>>,
    /// The pane shortcuts act on: one of the tiled panes, or the file viewer.
    active_pane: Entity<Pane>,
    /// The tiled pane that was active last, where new terminals and chats go
    /// while the file viewer is active.
    last_terminal_pane: Entity<Pane>,
    /// Every file opens here, between the sidebar and the tiled panes at
    /// full height, rather than among the terminals. Shown while it has
    /// files.
    viewer: Entity<Pane>,
    /// The share of the width beside the sidebar the file viewer takes.
    viewer_share: f32,
    /// At the normal size; drawn at the app's scale.
    sidebar_width: f32,
    sidebar_visible: bool,
    collapsed: [bool; 4],
    /// The share of the height Files and Chats divide that goes to Files.
    files_share: f32,
    /// The share of the height Files, Git and Chats divide that goes to Git.
    git_share: f32,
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
    /// `⌘P`'s list for going to a file by name.
    quick_open: Entity<QuickOpen>,
    /// Tabs closed by hand, the last closed last, for `⌘Z` to bring back.
    closed: Vec<ClosedTab>,
}

/// A tab closed by hand, kept so `⌘Z` can put it back where it was.
struct ClosedTab {
    id: EntityId,
    /// When it closed: `⌘Z` undoes whichever close came last.
    at: Instant,
    /// The pane it was in, kept even when closing the tab removed it.
    pane: Entity<Pane>,
    index: usize,
    /// The width its tab had been dragged to.
    width: Option<Pixels>,
    /// The tab itself, still running, for a short while after it closed:
    /// the same shell with its scrollback, or the same chat mid-reply.
    live: Option<PaneItem>,
    /// How to start it again once the running one has been let go.
    saved: SavedTab,
    /// Where its pane was, when closing the tab removed the pane.
    removed: Option<RemovedPane>,
    /// Lets the running tab go when its time is up.
    _let_go: Task<()>,
}

/// Where a pane was that closing its last tab removed.
struct RemovedPane {
    /// The layout just before and just after: while nothing else has
    /// changed it, going back to the one before is exact.
    before: Node<Entity<Pane>>,
    after: Node<Entity<Pane>>,
    /// A pane that was beside it, and on which side of that pane, for when
    /// the layout has changed since.
    beside: Option<(Entity<Pane>, Direction)>,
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
    link: Option<MenuLink>,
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
    pub fn new(place: Place, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let root = match &place {
            Place::Folder(root) => root.clone(),
            Place::Ssh(_) => crate::platform::home_dir().unwrap_or_default(),
        };
        let file_tree = cx.new(|cx| FileTree::new(root.clone(), cx));
        cx.subscribe_in(
            &file_tree,
            window,
            |this, _, event: &FileTreeEvent, window, cx| match event {
                FileTreeEvent::OpenFile(path, line) => {
                    this.open_file(path.clone(), *line, window, cx)
                }
                FileTreeEvent::Dismissed => this.focus_active_pane(window, cx),
                FileTreeEvent::Menu { position, path } => {
                    this.open_path_menu(*position, path.clone(), cx)
                }
            },
        )
        .detach();

        let quick_open = cx.new(|cx| QuickOpen::new(root.clone(), window, cx));
        cx.subscribe_in(
            &quick_open,
            window,
            |this, quick_open, event: &QuickOpenEvent, window, cx| {
                if let QuickOpenEvent::Open(path, line) = event {
                    this.open_file(path.clone(), *line, window, cx);
                }
                // Esc, and a file the system opens rather than the viewer,
                // leave focus in the list's box, which is gone.
                if quick_open.focus_handle(cx).is_focused(window) {
                    this.focus_active_pane(window, cx);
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

        let git_panel = cx.new(|cx| GitPanel::new(root.clone(), cx));
        cx.subscribe_in(
            &git_panel,
            window,
            |this, _, event: &GitPanelEvent, window, cx| match event {
                GitPanelEvent::OpenFile(path) => this.open_file(path.clone(), None, window, cx),
                GitPanelEvent::Menu { position, path } => {
                    this.open_path_menu(*position, path.clone(), cx)
                }
                GitPanelEvent::Dismissed => this.focus_active_pane(window, cx),
            },
        )
        .detach();
        // A window on another machine has no Git section.
        if matches!(place, Place::Folder(_)) {
            git_panel.update(cx, |panel, cx| panel.refresh(cx));
        }

        cx.observe_window_activation(window, |this, window, cx| {
            this.window_active = window.is_window_active();
            if this.window_active {
                // Catch up on whatever changed while the app was in the
                // background. A window on another machine shows neither.
                if this.remote().is_none() {
                    this.file_tree.update(cx, |tree, cx| tree.refresh(cx));
                    this.sessions.update(cx, |sessions, cx| sessions.rescan(cx));
                    this.git_panel.update(cx, |panel, cx| panel.refresh(cx));
                }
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
        let viewer = cx.new(|cx| Pane::file_viewer(window, cx));
        Self::observe_pane(&viewer, window, cx);
        window.set_window_title(&window_title(&place));

        let mut this = Self {
            place,
            root,
            focus_handle: cx.focus_handle(),
            file_tree,
            sessions,
            git_panel,
            center: Node::Leaf(pane.clone()),
            active_pane: pane.clone(),
            last_terminal_pane: pane.clone(),
            viewer,
            viewer_share: VIEWER_SHARE,
            sidebar_width: 280.,
            sidebar_visible: true,
            collapsed: [false; 4],
            files_share: 0.5,
            // Files, Git and Chats start with a third each.
            git_share: 1. / 3.,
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
            quick_open,
            closed: Vec::new(),
        };

        // Come back the way this workspace was left, if it has been open before.
        match cx.global::<Store>().layout_for(&this.place) {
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

        let place = this.place.clone();
        let handle = window.window_handle();
        cx.update_global::<Store, _>(|store, _| store.workspace_opened(&place, handle));
        undo_close::window_opened(&place, cx);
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
        let (files, active_file) =
            match self.snapshot_node(&Node::Leaf(self.viewer.clone()), &chats, cx) {
                SavedNode::Pane { tabs, active } => (tabs, active),
                SavedNode::Split { .. } => (Vec::new(), 0),
            };
        let terminal_pane = self.terminal_pane();
        SavedLayout {
            sidebar_width: self.sidebar_width,
            sidebar_visible: self.sidebar_visible,
            collapsed: [
                self.collapsed[SECTION_TERMINALS],
                self.collapsed[SECTION_FILES],
                self.collapsed[SECTION_CHATS],
            ],
            files_share: self.files_share,
            git_collapsed: self.collapsed[SECTION_GIT],
            git_share: self.git_share,
            tree,
            active_pane: self
                .panes()
                .iter()
                .position(|pane| *pane == terminal_pane)
                .unwrap_or(0),
            files,
            active_file,
            viewer_share: self.viewer_share,
        }
    }

    /// The chat running in each agent terminal, so it can be resumed later.
    fn running_chats(&self, cx: &App) -> HashMap<EntityId, SavedChat> {
        self.chats_among(&self.tiled_items(cx), cx)
    }

    /// Every tab in the tiled panes: the terminals and chats.
    fn tiled_items(&self, cx: &App) -> Vec<PaneItem> {
        self.panes()
            .iter()
            .flat_map(|pane| pane.read(cx).items().to_vec())
            .collect()
    }

    /// The chat each of `items` has open, where that can be told.
    fn chats_among(&self, items: &[PaneItem], cx: &App) -> HashMap<EntityId, SavedChat> {
        let mut chats = HashMap::new();
        // A chat shown as a page knows which chat it is.
        for item in items {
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
        let sessions = self.sessions.read(cx);
        let agents: Vec<_> = items
            .iter()
            .filter_map(|item| {
                let entity = item.as_terminal()?;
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
                        saved_tab(item, chats.get(&item.entity_id()).cloned(), width, cx)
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
        if cx.global::<Store>().layout_for(&self.place).as_ref() != Some(&layout) {
            let place = self.place.clone();
            cx.update_global::<Store, _>(|store, _| store.save_layout(&place, layout));
        }
    }

    /// The user is closing this workspace's window.
    fn window_closing(&mut self, cx: &mut Context<Self>) {
        self.save_layout(cx);
        let place = self.place.clone();
        cx.update_global::<Store, _>(|store, _| store.workspace_closed(&place));
        // Another window's `⌘Z` can bring it back, from the layout just saved.
        undo_close::window_closed(place, cx);
    }

    /// Rebuilds panes, tabs and sidebar from a remembered layout. Terminals
    /// start fresh shells in their old folders; chats are resumed.
    fn restore(&mut self, layout: SavedLayout, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_width = layout.sidebar_width.clamp(SIDEBAR_MIN, SIDEBAR_MAX);
        self.sidebar_visible = layout.sidebar_visible;
        let [terminals, files, chats] = layout.collapsed;
        self.collapsed = [terminals, files, chats, layout.git_collapsed];
        if layout.files_share.is_finite() {
            self.files_share = layout.files_share.clamp(0.05, 0.95);
        }
        if layout.git_share.is_finite() {
            self.git_share = layout.git_share.clamp(0.05, 0.9);
        }
        if layout.viewer_share.is_finite() {
            self.viewer_share = layout.viewer_share.clamp(0.1, 0.9);
        }
        self.center = self.restore_node(&layout.tree, window, cx);
        // The files in the viewer, showing the one that was.
        let mut showing = None;
        for (index, tab) in layout.files.iter().enumerate() {
            let restored = self.restore_file(tab, window, cx);
            if index == layout.active_file {
                showing = restored;
            }
        }
        if let Some(index) = showing.and_then(|item| self.viewer.read(cx).index_of(item)) {
            self.viewer
                .update(cx, |pane, cx| pane.activate(index, window, cx));
        }

        let saved_active = self.panes().get(layout.active_pane).cloned();
        // A layout from before the file viewer may have had panes of files,
        // which went to the viewer and left those panes empty.
        for pane in self.panes() {
            if pane.read(cx).is_empty() {
                self.center.remove(&pane);
            }
        }
        let panes = self.panes();
        let active = saved_active
            .clone()
            .filter(|pane| self.center.contains(pane))
            .or_else(|| panes.first().cloned())
            .expect("a layout always has a pane");
        self.active_pane = active.clone();
        self.last_terminal_pane = active.clone();
        active.update(cx, |pane, cx| pane.set_active(true, cx));
        let no_files = self.viewer.read(cx).is_empty();
        // A workspace with nothing in it would be a dead end.
        if no_files && panes.iter().all(|pane| pane.read(cx).is_empty()) {
            self.spawn_terminal(&active, None, window, cx);
        }
        // Where a pane of files was active, the viewer they went to is.
        if !no_files && saved_active.is_some_and(|pane| !self.center.contains(&pane)) {
            let viewer = self.viewer.clone();
            self.set_active_pane(&viewer, cx);
        }
        self.sync_open_sessions(cx);
        self.focus_active_pane(window, cx);
    }

    /// Reopens a file the layout had open, in the file viewer, if it can
    /// still be shown here. Gives back its tab.
    fn restore_file(
        &mut self,
        tab: &SavedTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<EntityId> {
        let SavedTab::File { path, .. } = tab else {
            return None;
        };
        // Coming back must not start other programs.
        if !path.is_file() || file_view::opening_for(path) != Opening::Here {
            return None;
        }
        let viewer = self.viewer.clone();
        if viewer.read(cx).index_of_file(path, cx).is_some() {
            return None;
        }
        let opened = viewer.read(cx).items().len();
        let view = self.new_file_view(path.clone(), None, window, cx);
        let id = view.entity_id();
        viewer.update(cx, |pane, cx| {
            pane.insert_item(usize::MAX, PaneItem::File(view), window, cx)
        });
        self.quick_open
            .update(cx, |list, _| list.note_opened(path.clone()));
        restore_look(&viewer, opened, tab, cx);
        Some(id)
    }

    /// Starts a remembered tab again in `pane`: a terminal in its old
    /// folder, resuming the chat it ran, or a chat shown as a page. A file
    /// goes to the file viewer instead.
    fn restore_tab(
        &mut self,
        pane: &Entity<Pane>,
        tab: &SavedTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match tab {
            SavedTab::Terminal {
                cwd,
                chat,
                view: Some(agent),
                model,
                effort,
                ..
            } => {
                let options = AgentOptions {
                    agent: *agent,
                    remote: self.remote().cloned(),
                    cwd: cwd.clone(),
                    resume: chat.as_ref().map(|chat| chat.id.clone()),
                    title: chat.as_ref().map(|chat| chat.title.clone()),
                    model: model.clone(),
                    effort: effort.clone(),
                };
                self.add_agent_view(pane, options, window, cx);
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
                    ssh: None,
                };
                self.spawn_terminal(pane, Some(options), window, cx);
            }
            // Saved before the file viewer: the file goes there.
            SavedTab::File { .. } => {
                self.restore_file(tab, window, cx);
            }
        }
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
                    self.restore_tab(&pane, tab, window, cx);
                    restore_look(&pane, opened, tab, cx);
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

    /// The tiled panes, which hold the terminals and chats.
    fn panes(&self) -> Vec<Entity<Pane>> {
        self.center.leaves()
    }

    /// Whether `pane` is one of this window's: a tiled pane or the viewer.
    fn has_pane(&self, pane: &Entity<Pane>) -> bool {
        *pane == self.viewer || self.center.contains(pane)
    }

    /// The pane new terminals and chats go in: the active one, or while the
    /// file viewer is active, the tiled pane that was active before it.
    fn terminal_pane(&self) -> Entity<Pane> {
        if self.center.contains(&self.active_pane) {
            return self.active_pane.clone();
        }
        if self.center.contains(&self.last_terminal_pane) {
            return self.last_terminal_pane.clone();
        }
        self.panes()
            .into_iter()
            .next()
            .expect("there is always a pane")
    }

    fn set_active_pane(&mut self, pane: &Entity<Pane>, cx: &mut Context<Self>) {
        if self.active_pane != *pane {
            self.active_pane
                .update(cx, |pane, cx| pane.set_active(false, cx));
            self.active_pane = pane.clone();
        }
        if self.center.contains(pane) {
            self.last_terminal_pane = pane.clone();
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
        if self.ticks % FRESHEN_EVERY == 0 {
            self.keep_summaries_fresh(cx);
        }
        // The Git section keeps up with agents' edits and commits while it
        // is in sight; folded, only its header's branch and counts show.
        if self.window_active && self.sidebar_visible && self.remote().is_none() {
            let every = if self.collapsed[SECTION_GIT] {
                GIT_FOLDED_EVERY
            } else {
                GIT_EVERY
            };
            if self.ticks % every == 0 {
                self.git_panel.update(cx, |panel, cx| panel.refresh(cx));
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
        // The file showing in the viewer keeps up with changes on disk.
        if let Some(PaneItem::File(file)) = self.viewer.read(cx).active_item().cloned() {
            file.update(cx, |file, cx| file.check_for_changes(cx));
        }
        if any_changed {
            // An agent exiting frees its chat to be resumed again.
            self.sync_open_sessions(cx);
            cx.notify();
        }
    }

    // ---- terminals ----------------------------------------------------------

    /// The machine this window is on, when it is not this one.
    fn remote(&self) -> Option<&SshTarget> {
        match &self.place {
            Place::Ssh(target) => Some(target),
            Place::Folder(_) => None,
        }
    }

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
        let options = match self.remote() {
            // Every terminal in a window on another machine is a
            // connection to it, wherever it was asked to start. A command
            // is run there, in place of a shell.
            Some(target) => SpawnOptions {
                cwd: self.root.clone(),
                command: options.as_ref().and_then(|options| options.command.clone()),
                label: options.and_then(|options| options.label),
                agent: None,
                session_id: None,
                workspace_root: self.root.clone(),
                ssh: Some(target.clone()),
            },
            None => options.unwrap_or_else(|| SpawnOptions {
                cwd: self.default_cwd(pane, cx),
                command: None,
                label: None,
                agent: None,
                session_id: None,
                workspace_root: self.root.clone(),
                ssh: None,
            }),
        };
        match TerminalView::spawn(options, window, cx) {
            Ok(terminal) => pane.update(cx, |pane, cx| {
                pane.add_item(PaneItem::Terminal(terminal), window, cx)
            }),
            Err(error) => eprintln!("nexus: failed to start terminal: {error:#}"),
        }
    }

    /// Starts a new chat, shown as a page, on `model` of the agent that
    /// offers it, or else on the model last picked for a chat. The model
    /// decides which agent runs it: Claude Code, unless one of Codex's was
    /// picked.
    fn spawn_chat(
        &mut self,
        pane: &Entity<Pane>,
        model: Option<(Agent, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // In a window on another machine the agent runs there. No folder
        // is open there for the chat to be in: it goes where the chat
        // beside it is, or else to the home folder there.
        let remote = self.remote().cloned();
        let cwd = match (&remote, pane.read(cx).active_item()) {
            (None, _) => self.root.clone(),
            (Some(_), Some(PaneItem::Agent(view))) => view.read(cx).cwd(),
            (Some(_), _) => PathBuf::new(),
        };
        let store = cx.global::<Store>();
        let model = model.or_else(|| {
            store
                .chat_model()
                .map(|(agent, model)| (agent, model.to_string()))
        });
        // The level of thinking last picked goes with the model it was
        // picked for.
        let effort = model
            .as_ref()
            .filter(|(agent, model)| store.chat_model() == Some((*agent, model.as_str())))
            .and_then(|_| store.chat_effort().map(str::to_owned));
        let (agent, model) = match model {
            Some((agent, model)) => (agent, Some(model)),
            None => (Agent::Claude, None),
        };
        let options = AgentOptions {
            agent,
            remote,
            cwd,
            resume: None,
            title: None,
            model,
            effort,
        };
        self.add_agent_view(pane, options, window, cx);
    }

    /// Signs in the agent of `chat`, on the machine it runs on: the
    /// agent's own command for that runs in a terminal beside the chat,
    /// where its link and code can be followed. The tab closes once it
    /// has signed in, and the chat picks the sign-in up.
    fn sign_in(
        &mut self,
        pane: &Entity<Pane>,
        chat: WeakEntity<AgentView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = chat.upgrade() else { return };
        let (command, cwd, label, machine) = {
            let view = view.read(cx);
            let label = format!("Sign in to {}", view.agent.label());
            (view.sign_in_command(), view.cwd(), label, view.remote().cloned())
        };
        let options = match machine {
            // Left open on a shell there if it fails, so why can be read.
            Some(target) => SpawnOptions {
                cwd: self.root.clone(),
                command: Some(format!("{command} && exit; exec \"$SHELL\" -l")),
                label: Some(label),
                agent: None,
                session_id: None,
                workspace_root: self.root.clone(),
                ssh: Some(target),
            },
            None => SpawnOptions {
                cwd,
                command: Some(sign_in_here(command)),
                label: Some(label),
                agent: None,
                session_id: None,
                workspace_root: self.root.clone(),
                ssh: None,
            },
        };
        let terminal = match TerminalView::spawn(options, window, cx) {
            Ok(terminal) => terminal,
            Err(error) => return eprintln!("nexus: failed to start terminal: {error:#}"),
        };
        cx.subscribe(&terminal, move |_, _, event: &TerminalEvent, cx| {
            if matches!(event, TerminalEvent::Closed) {
                let _ = chat.update(cx, |view, cx| view.signed_in(cx));
            }
        })
        .detach();
        pane.update(cx, |pane, cx| pane.add_item(PaneItem::Terminal(terminal), window, cx));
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

    /// `/new` in chat `item`: a new chat in the same folder, on the same
    /// model and level of thinking, takes its tab. The old chat is stopped
    /// and stays in the agent's history.
    fn start_chat_over(
        &mut self,
        pane: &Entity<Pane>,
        item: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(PaneItem::Agent(view)) = pane
            .read(cx)
            .items()
            .iter()
            .find(|tab| tab.entity_id() == item)
            .cloned()
        else {
            return;
        };
        let options = {
            let view = view.read(cx);
            AgentOptions {
                agent: view.agent,
                remote: view.remote().cloned(),
                cwd: view.cwd(),
                resume: None,
                title: None,
                model: view.picked_model().map(str::to_owned),
                effort: view.picked_effort().map(str::to_owned),
            }
        };
        let replacement = cx.new(|cx| AgentView::new(options, window, cx));
        self.replace_tab(pane, item, PaneItem::Agent(replacement), window, cx);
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
        // A chat on another machine stays a page: a terminal here would
        // run this machine's agent, which does not have the chat.
        if self.remote().is_some() {
            return;
        }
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
                    ssh: None,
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
                    remote: None,
                    cwd: terminal.read(cx).cwd(),
                    resume: chat.as_ref().map(|chat| chat.id.clone()),
                    title: chat.map(|chat| chat.title),
                    model: None,
                    effort: None,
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
        let pane = self.terminal_pane();
        let options = AgentOptions {
            agent: session.agent,
            // The chats listed are this machine's.
            remote: None,
            cwd,
            resume: Some(session.id.clone()),
            title: Some(session.title.clone()),
            model: None,
            effort: None,
        };
        self.add_agent_view(&pane, options, window, cx);
        if self.pinned_chats.contains(&session.id) {
            self.arrange_pinned_tabs(cx);
        }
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

    /// Each tiled pane and the tab it shows, as the summaries over the
    /// panes describe them.
    fn summary_entries(&self, cx: &App) -> Vec<PaneEntry> {
        let chats = self.running_chats(cx);
        let sessions = self.sessions.read(cx);
        let chat_of = |item: &PaneItem| {
            chats
                .get(&item.entity_id())
                .and_then(|chat| sessions.session(&chat.id))
        };
        self.panes()
            .into_iter()
            .map(|pane| {
                let id = pane.entity_id();
                let current = pane == self.active_pane;
                let pane = pane.read(cx);
                let position = pane.active_index();
                let shown = pane
                    .active_item()
                    .map(|item| summary_tab(item, chat_of(item), cx));
                let hidden_chats = pane
                    .items()
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| *index != position)
                    .filter_map(|(_, item)| chat_of(item))
                    .collect();
                PaneEntry {
                    pane: id,
                    shown,
                    position,
                    tabs: pane.items().len(),
                    hidden_chats,
                    current,
                }
            })
            .collect()
    }

    /// Has the summary of each chat open in the window made again once the
    /// chat settles after moving on, so `⌘I` finds them ready.
    fn keep_summaries_fresh(&self, cx: &mut Context<Self>) {
        let chats = self.running_chats(cx);
        if chats.is_empty() {
            return;
        }
        let mut open = Vec::new();
        {
            let sessions = self.sessions.read(cx);
            for pane in self.panes() {
                for item in pane.read(cx).items() {
                    let Some(chat) = chats.get(&item.entity_id()) else {
                        continue;
                    };
                    let status = match item {
                        PaneItem::Terminal(terminal) => terminal.read(cx).status(),
                        PaneItem::Agent(view) => view.read(cx).status(),
                        PaneItem::File(_) => continue,
                    };
                    if let Some(session) = sessions.session(&chat.id) {
                        open.push((session, status == Status::Working));
                    }
                }
            }
        }
        for (session, working) in open {
            Summaries::keep_fresh(&session, working, cx);
        }
    }

    /// Shows what each tab is about on the panes themselves, or stops.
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
        Summaries::follow(cx);
        // A chat started moments ago may not be listed yet.
        self.sessions.update(cx, |sessions, cx| sessions.rescan(cx));
        let entries = self.summary_entries(cx);
        let panel = cx.new(|cx| SummaryPanel::new(entries, window, cx));
        cx.subscribe_in(&panel, window, |this, _, event: &SummaryPanelEvent, window, cx| {
            match event {
                SummaryPanelEvent::Show(pane) => this.show_pane(*pane, window, cx),
                SummaryPanelEvent::Flip { pane, delta } => this.flip_tab(*pane, *delta, cx),
                SummaryPanelEvent::Dismissed => this.close_summary_panel(true, window, cx),
                SummaryPanelEvent::Left => this.close_summary_panel(false, window, cx),
            }
        })
        .detach();
        // The cards over the panes are drawn here, from the panel's state.
        cx.observe(&panel, |_, _, cx| cx.notify()).detach();
        window.focus(&panel.focus_handle(cx));
        self.summary_panel = Some(panel);
        cx.notify();
    }

    /// Stops showing the summaries; `refocus` puts focus back on the tab
    /// that had it, for when the summaries still have it.
    fn close_summary_panel(&mut self, refocus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.summary_panel.take().is_some() {
            if refocus {
                self.focus_active_pane(window, cx);
            }
            cx.notify();
        }
    }

    /// Goes to the pane `pane`, as it is showing, closing the summaries.
    fn show_pane(&mut self, pane: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.panes().into_iter().find(|each| each.entity_id() == pane);
        self.close_summary_panel(found.is_none(), window, cx);
        if let Some(pane) = found {
            self.set_active_pane(&pane, cx);
            pane.read(cx).focus_active(window, cx);
            cx.notify();
        }
    }

    /// Flips the pane `pane` to the tab `delta` places along, with the
    /// summaries left open over it.
    fn flip_tab(&mut self, pane: EntityId, delta: isize, cx: &mut Context<Self>) {
        let Some(pane) = self.panes().into_iter().find(|each| each.entity_id() == pane) else {
            return;
        };
        pane.update(cx, |pane, cx| pane.show_next(delta, cx));
        if let Some(panel) = self.summary_panel.clone() {
            let entries = self.summary_entries(cx);
            panel.update(cx, |panel, cx| panel.set_entries(entries, cx));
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
                FileViewEvent::LinkMenu(position, link) => {
                    this.open_link_menu(*position, link.clone(), cx)
                }
                FileViewEvent::OpenPath(path) => this.open_file(path.clone(), None, window, cx),
                FileViewEvent::OpenAt(path, line) => {
                    this.open_file(path.clone(), Some(*line), window, cx)
                }
                FileViewEvent::ReviewStep { path, last } => {
                    this.review_step(view.clone(), path.clone(), *last, window, cx)
                }
            },
        )
        .detach();
        view
    }

    /// Shows a file in the file viewer, at `line` if one is given: in its
    /// tab if it has one, or else in a new tab there.
    pub fn open_file(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_file(path, line, window, cx);
    }

    /// Opens a file as [`Self::open_file`] does, and gives back its viewer
    /// when it is shown here: whether it was already open, and so whether
    /// it has a tab of its own now.
    fn show_file(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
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
        self.quick_open
            .update(cx, |list, _| list.note_opened(path.clone()));
        if let Some(file) = self.go_to_open_file(&path, window, cx) {
            file.update(cx, |file, cx| file.go_to_line(line, cx));
            return Some((file, true));
        }

        let view = self.new_file_view(path.clone(), line, window, cx);
        self.viewer.update(cx, |pane, cx| {
            pane.add_item(PaneItem::File(view.clone()), window, cx)
        });
        self.file_tree.update(cx, |tree, cx| tree.reveal(&path, cx));
        cx.notify();
        Some((view, false))
    }

    /// Brings forward the viewer's tab already showing `path`, if it has
    /// one.
    fn go_to_open_file(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<FileView>> {
        let index = self.viewer.read(cx).index_of_file(path, cx)?;
        let file = self.viewer.update(cx, |pane, cx| {
            pane.activate(index, window, cx);
            match pane.active_item() {
                Some(PaneItem::File(file)) => Some(file.clone()),
                _ => None,
            }
        });
        self.file_tree.update(cx, |tree, cx| tree.reveal(path, cx));
        file
    }

    /// Shows a file a chat changed with the chat's changes marked in it,
    /// at `line` or else at the first change.
    fn review_file(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        chat: WeakEntity<AgentView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((view, was_open)) = self.show_file(path, line, window, cx) else {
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
            return self.open_file(path, None, window, cx);
        }
        if let Some(file) = self.go_to_open_file(&path, window, cx) {
            file.update(cx, |file, cx| file.review(chat, start, false, cx));
            return;
        }
        let pane = self.viewer.clone();
        if pane.read(cx).index_of(from.entity_id()).is_none() {
            return;
        }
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
        self.file_tree.update(cx, |tree, cx| tree.reveal(&path, cx));
        cx.notify();
    }

    fn open_link(&mut self, target: &LinkTarget, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            LinkTarget::Url(url) => cx.open_url(url),
            LinkTarget::File { path, is_dir, .. } if *is_dir => {
                self.sidebar_visible = true;
                self.collapsed[SECTION_FILES] = false;
                self.file_tree.update(cx, |tree, cx| tree.reveal(path, cx));
                cx.notify();
            }
            LinkTarget::File { path, line, .. } => self.open_file(path.clone(), *line, window, cx),
        }
    }

    /// Shows a file an agent asked to open, as a click on it in its chat
    /// would: with the chat's changes marked when `review` names the chat.
    /// The keyboard stays where it was, since the person may be typing
    /// their next message, unless it was in the viewer, whose new tab then
    /// has it.
    fn show_for_agent(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        review: Option<WeakEntity<AgentView>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let viewer = self.viewer.read(cx).focus_handle(cx);
        let kept = window
            .focused(cx)
            .filter(|focused| !viewer.contains(focused, window));
        match review {
            Some(chat) => self.review_file(path, line, chat, window, cx),
            None => {
                let is_dir = path.is_dir();
                let target = LinkTarget::File {
                    file_url: None,
                    path,
                    line,
                    column: None,
                    is_dir,
                };
                self.open_link(&target, window, cx);
            }
        }
        if let Some(focused) = kept {
            window.focus(&focused);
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
            PaneEvent::Emptied if *pane == self.viewer => self.viewer_emptied(window, cx),
            PaneEvent::Emptied => self.remove_pane(pane, window, cx),
            PaneEvent::Closed { item, index, width } => {
                self.remember_closed(pane, item, *index, *width, window, cx)
            }
            PaneEvent::Changed => {
                self.sync_open_sessions(cx);
                if *pane == self.active_pane {
                    self.reveal_active_file(cx);
                }
                cx.notify();
            }
            PaneEvent::Open(target) => self.open_link(target, window, cx),
            PaneEvent::Split(direction) => self.split_pane(pane, *direction, window, cx),
            PaneEvent::ContextMenu {
                position,
                item,
                link,
            } => self.open_item_menu(
                *position,
                pane.clone(),
                *item,
                MenuOrigin::TerminalText,
                link.clone(),
                cx,
            ),
            PaneEvent::LinkMenu(position, link) => self.open_link_menu(*position, link.clone(), cx),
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
                    path.map(MenuLink::file),
                    cx,
                )
            }
            PaneEvent::TabDropped {
                item,
                from,
                placement,
            } => self.move_tab(*item, *from, pane, *placement, window, cx),
            PaneEvent::CopyChatId { item } => {
                // Worked out as the tab's right-click menu does, so a
                // terminal running an agent gives the chat it has open.
                if let Some(chat) = self.running_chats(cx).remove(item) {
                    cx.write_to_clipboard(ClipboardItem::new_string(chat.id));
                    pane.update(cx, |pane, cx| pane.show_copied(*item, cx));
                }
            }
            PaneEvent::NewTerminal => {
                self.dismiss_item_menu(cx);
                self.spawn_terminal(pane, None, window, cx)
            }
            PaneEvent::NewChat { agent, model } => {
                self.spawn_chat(pane, Some((*agent, model.clone())), window, cx)
            }
            PaneEvent::StartOver { item } => self.start_chat_over(pane, *item, window, cx),
            PaneEvent::SignIn { chat } => self.sign_in(pane, chat.clone(), window, cx),
            PaneEvent::Review { path, line, chat } => {
                self.review_file(path.clone(), *line, chat.clone(), window, cx)
            }
            PaneEvent::Show { path, line, review } => {
                self.show_for_agent(path.clone(), *line, review.clone(), window, cx)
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
            .chain([self.viewer.clone()])
            .find(|pane| pane.entity_id() == from)
        else {
            return;
        };
        // Files stay in the file viewer, and terminals and chats out of it.
        let is_file = {
            let source = source.read(cx);
            source
                .index_of(item)
                .is_some_and(|index| matches!(source.items()[index], PaneItem::File(_)))
        };
        if is_file != (*target == self.viewer) {
            return;
        }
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
            ssh: None,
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
        link: Option<MenuLink>,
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
            link,
            anchor: None,
        });
        cx.notify();
    }

    /// Opens the menu for a file or folder that is not a tab.
    fn open_path_menu(&mut self, position: Point<Pixels>, path: PathBuf, cx: &mut Context<Self>) {
        self.open_link_menu(position, MenuLink::file(path), cx);
    }

    fn open_link_menu(&mut self, position: Point<Pixels>, link: MenuLink, cx: &mut Context<Self>) {
        let pane = self.active_pane.clone();
        let item = pane.entity_id();
        self.open_item_menu(position, pane, item, MenuOrigin::Link, Some(link), cx);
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
                if let Some(path) = menu.link.as_ref().and_then(|link| link.path.as_ref()) {
                    // Something that has since gone is shown by the nearest
                    // folder that is still there.
                    let shown = path.ancestors().find(|path| path.exists());
                    cx.reveal_path(shown.unwrap_or(path));
                }
                return;
            }
            (MenuChoice::CopyDestination, _) => {
                if let Some(text) = menu.link.and_then(|link| {
                    link.path.map(|path| path.to_string_lossy().into_owned())
                        .or_else(|| link.url.map(String::from))
                }) {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                return;
            }
            (MenuChoice::OpenInChrome, _) => {
                if let Some(url) = menu.link.and_then(|link| link.url) {
                    let open = cx.background_spawn(async move { crate::platform::open_in_chrome(&url) });
                    cx.spawn_in(window, async move |_, cx| {
                        if let Err(error) = open.await {
                            let _ = cx.update(|window, cx| {
                                window.prompt(
                                    gpui::PromptLevel::Warning,
                                    "Couldn’t open the link in Google Chrome",
                                    Some(&error.to_string()),
                                    &["OK"],
                                    cx,
                                )
                            });
                        }
                    }).detach();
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
        if !self.has_pane(&menu.pane) {
            return;
        }
        let close = match choice {
            MenuChoice::Split(direction) => {
                self.split_pane(&menu.pane, direction, window, cx);
                false
            }
            MenuChoice::NewChat => {
                self.spawn_chat(&menu.pane, None, window, cx);
                false
            }
            MenuChoice::NewTerminal => {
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
            // A new chat's row stands out from the rest.
            let tint = match choice {
                Some(MenuChoice::NewChat) => theme::accent(),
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
        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some(link) = &menu.link {
            if link.url.is_some() {
                rows.push(row("menu-chrome", "external", "Open in Chrome", Some(MenuChoice::OpenInChrome)));
            }
            if link.path.is_some() {
                rows.push(row(
                    "menu-reveal",
                    "folder-open",
                    crate::platform::reveal_label(),
                    Some(MenuChoice::Reveal),
                ));
            }
            let label = if link.path.is_some() { "Copy Path" } else { "Copy Link" };
            rows.push(row("menu-copy-link", "copy", label, Some(MenuChoice::CopyDestination)));
            if menu.origin != MenuOrigin::Link {
                rows.push(separator());
            }
        }
        match menu.origin {
            MenuOrigin::Link => {}
            MenuOrigin::NewTab => rows.extend([
                row("menu-new-chat", "sparkle", "Chat", Some(MenuChoice::NewChat)),
                row(
                    "menu-new-terminal",
                    "terminal",
                    "Terminal",
                    Some(MenuChoice::NewTerminal),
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
                // Marks are kept in the list of this machine's chats, and
                // only its agents can take a chat to a terminal.
                let runs_agent = menu.runs_agent && self.remote().is_none();
                if runs_agent {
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
                if runs_agent && !bookmarked {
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
                            .child(web_view::cover())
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
        let before = self.center.clone();
        if !self.center.remove(pane) {
            // The last pane stays open, showing its empty state.
            pane.read(cx).focus_active(window, cx);
            cx.notify();
            return;
        }
        // Closing its last tab emptied it: remember where it was, so `⌘Z`
        // puts the tab back in it, there.
        if let Some(closed) = self
            .closed
            .last_mut()
            .filter(|closed| closed.pane == *pane && closed.removed.is_none())
        {
            closed.removed = Some(RemovedPane {
                beside: before.beside(pane),
                before,
                after: self.center.clone(),
            });
        }
        if self.active_pane == *pane {
            let remaining = self.panes();
            let next = remaining[position.min(remaining.len() - 1)].clone();
            self.set_active_pane(&next, cx);
        }
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// The file viewer's last file closed. It hides, giving the terminals
    /// the whole width again, and they get the focus if it had it.
    fn viewer_emptied(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_pane == self.viewer {
            let pane = self.terminal_pane();
            self.set_active_pane(&pane, cx);
            self.focus_active_pane(window, cx);
        }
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
        let mut panes = self.panes();
        // The file viewer comes first, as it sits left of the tiled panes,
        // while it is showing.
        if !self.viewer.read(cx).is_empty() {
            panes.insert(0, self.viewer.clone());
        }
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
        if section == SECTION_GIT && !self.collapsed[section] {
            self.git_panel.update(cx, |panel, cx| panel.refresh(cx));
        }
        cx.notify();
    }

    /// How Files, Git and Chats divide the height between them, by weight.
    fn stack_weights(&self) -> [f32; 3] {
        let rest = 1. - self.git_share;
        [
            rest * self.files_share,
            self.git_share,
            rest * (1. - self.files_share),
        ]
    }

    fn set_stack_weights(&mut self, [files, git, chats]: [f32; 3]) {
        let total = files + git + chats;
        if !(total > 0.) || !(files + chats > 0.) {
            return;
        }
        self.git_share = git / total;
        self.files_share = files / (files + chats);
    }

    /// The Git section header's button: sync with the upstream branch,
    /// when there is one. The section reads the repository again by itself.
    fn git_actions(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if !self.git_panel.read(cx).can_sync() {
            return Vec::new();
        }
        vec![icon_button("sidebar-git-sync", "sync")
            .size(px(20.))
            .tooltip(|_, cx| cx.new(|_| TextTip("Pull, then Push".into())).into())
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.git_panel.update(cx, |panel, cx| panel.sync(cx));
            }))
            .into_any_element()]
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
        let remote = self.remote().is_some();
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
                let pane = this.terminal_pane();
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

        let git_detail = self.git_panel.read(cx).summary();
        let git_actions = self.git_actions(cx);
        let open = STACK.map(|section| !self.collapsed[section]);
        let weights = self.stack_weights();
        let mut sections = Vec::new();
        for (place, (section, title, detail, actions)) in [
            (SECTION_FILES, "FILES", root_name, file_actions),
            (SECTION_GIT, "GIT", git_detail, git_actions),
            (SECTION_CHATS, "CHATS", chat_detail, chat_actions),
        ]
        .into_iter()
        .enumerate()
        {
            sections.push(
                div()
                    .relative()
                    .flex_none()
                    .child(self.render_section_header(section, title, detail, actions, cx))
                    // With a list open above and below, the line over a
                    // header drags.
                    .when(stack_line_moves(&open, place), |header| {
                        header.child(
                            div()
                                .id(("section-resize", place))
                                .absolute()
                                .left_0()
                                .right_0()
                                .top(px(-4.))
                                .h(px(7.))
                                // Keeps the header under it from taking
                                // the press as a click to collapse.
                                .occlude()
                                .cursor_row_resize()
                                .on_drag(SectionDrag { line: place }, |_, _, _, cx| {
                                    cx.new(|_| EmptyView)
                                }),
                        )
                    })
                    .into_any_element(),
            );
            if open[place] {
                let body = match section {
                    SECTION_FILES => self.file_tree.clone().into_any_element(),
                    SECTION_GIT => self.git_panel.clone().into_any_element(),
                    _ => self.sessions.clone().into_any_element(),
                };
                sections.push(section_body(weights[place]).child(body).into_any_element());
            }
        }

        div()
            .relative()
            .w(px(self.sidebar_width))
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
                        .map(|rows| {
                            // With no files or chats below, they have the
                            // whole sidebar.
                            if remote {
                                rows.flex_1().min_h_0()
                            } else {
                                rows.flex_none().max_h(px(236.))
                            }
                        })
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .pb(px(4.))
                        .children(terminal_rows),
                )
            })
            // A window on another machine has none of this one's files or
            // chats to show.
            .when(!remote, |sidebar| {
                sidebar.child(
                    // Files, Git and Chats divide whatever height the
                    // terminals leave.
                    div()
                        .id("sidebar-sections")
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .children(sections)
                        .on_drag_move::<SectionDrag>(cx.listener(
                            |this, event: &DragMoveEvent<SectionDrag>, _, cx| {
                                let line = event.drag(cx).line;
                                let open = STACK.map(|section| !this.collapsed[section]);
                                // The headers keep their height; the open
                                // lists share the rest.
                                let header = f32::from(px(SECTION_HEADER));
                                let extent = f32::from(event.bounds.size.height)
                                    - header * STACK.len() as f32;
                                let offset = f32::from(event.event.position.y - event.bounds.top());
                                let min = SECTION_MIN * scale::get();
                                let mut weights = this.stack_weights();
                                if drag_stack_line(
                                    &mut weights,
                                    &open,
                                    line,
                                    offset,
                                    header,
                                    extent,
                                    min,
                                ) {
                                    this.set_stack_weights(weights);
                                    cx.notify();
                                }
                            },
                        )),
                )
            })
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
            px(10.)
        } else {
            // The traffic lights keep the system's size whatever the scale.
            gpui::px(80.)
        };
        let root_path: SharedString = match self.remote() {
            Some(target) => target.command().into(),
            None => display_path(&self.root).into(),
        };
        div()
            .id("titlebar")
            .h(theme::titlebar_height())
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .pl(leading)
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
                self.render_launch_button("launch-chat", "sparkle", theme::accent(), "Chat")
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.new_chat(&NewChat, window, cx);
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

    /// The tiled panes, with the file viewer down their left at full height,
    /// between them and the sidebar, while it has files open.
    fn render_panes(&self, center: AnyElement, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let viewer_open = !self.viewer.read(cx).is_empty();
        let share = if viewer_open { self.viewer_share } else { 0. };
        div()
            .id("panes")
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .when(viewer_open, |panes| {
                panes
                    .child(
                        div()
                            .h_full()
                            .min_w_0()
                            .overflow_hidden()
                            .w(relative(share))
                            .child(self.viewer.clone()),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .w(px(1.))
                            .h_full()
                            .bg(theme::border())
                            .child(
                                div()
                                    .id("viewer-resize")
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(px(-3.))
                                    .w(px(7.))
                                    .cursor_col_resize()
                                    .on_drag(ViewerDrag, |_, _, _, cx| cx.new(|_| EmptyView))
                                    // A double-click gives it its usual third back.
                                    .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                                        if event.click_count() == 2 {
                                            this.viewer_share = VIEWER_SHARE;
                                            cx.notify();
                                        }
                                    })),
                            ),
                    )
            })
            .child(
                div()
                    .h_full()
                    .min_w_0()
                    .overflow_hidden()
                    .w(relative(1. - share))
                    .child(center),
            )
            .on_drag_move::<ViewerDrag>(cx.listener(
                |this, event: &DragMoveEvent<ViewerDrag>, _, cx| {
                    let extent = f32::from(event.bounds.size.width);
                    let offset = f32::from(event.event.position.x - event.bounds.left());
                    // The viewer is the first of the two sections.
                    let min = VIEWER_MIN * scale::get();
                    let Some(share) = boundary_share(offset, extent, min) else {
                        return;
                    };
                    if (share - this.viewer_share).abs() > 0.0005 {
                        this.viewer_share = share;
                        cx.notify();
                    }
                },
            ))
    }

    fn render_node(&self, node: &Node<Entity<Pane>>, cx: &mut Context<Self>) -> AnyElement {
        match node {
            Node::Leaf(pane) => match &self.summary_panel {
                // While the summaries show, each pane has its own over it.
                Some(panel) => div()
                    .relative()
                    .size_full()
                    .child(pane.clone())
                    .children(SummaryPanel::overlay(panel, pane.entity_id(), cx))
                    .into_any_element(),
                None => pane.clone().into_any_element(),
            },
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

    // New terminals and chats go among the tiled panes, never in the file
    // viewer.

    fn new_terminal(&mut self, _: &NewTerminal, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.terminal_pane();
        self.spawn_terminal(&pane, None, window, cx);
    }

    fn new_chat(&mut self, _: &NewChat, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.terminal_pane();
        self.spawn_chat(&pane, None, window, cx);
    }

    /// `⌘L` puts what is selected in the file or terminal showing in a
    /// chat's message box, with the file and lines it is from; with nothing
    /// selected in a file, a mention of the file.
    fn add_to_chat(&mut self, _: &AddToChat, window: &mut Window, cx: &mut Context<Self>) {
        let quote = match self.active_pane.read(cx).active_item().cloned() {
            Some(PaneItem::File(file)) => file.read(cx).quote(),
            Some(PaneItem::Terminal(terminal)) => {
                let Some(text) = terminal
                    .read(cx)
                    .selected_text()
                    .filter(|text| !text.trim().is_empty())
                else {
                    return;
                };
                Quote {
                    path: None,
                    lines: None,
                    text: Some(text),
                }
            }
            Some(PaneItem::Agent(_)) | None => return,
        };
        if let Some(chat) = self.chat_to_add_to(window, cx) {
            chat.update(cx, |chat, cx| chat.add_quote(&quote, window, cx));
        }
    }

    /// The chat `⌘L` adds to: the one showing in the pane last used for
    /// terminals and chats, or else in another pane, or else one in a tab
    /// behind, brought forward. Failing all of them, a new one.
    fn chat_to_add_to(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<AgentView>> {
        let mut panes = vec![self.terminal_pane()];
        panes.extend(self.panes());
        let showing = panes.iter().find_map(|pane| match pane.read(cx).active_item() {
            Some(PaneItem::Agent(chat)) => Some(chat.clone()),
            _ => None,
        });
        if showing.is_some() {
            return showing;
        }
        for pane in self.panes() {
            let behind = pane.read(cx).items().iter().enumerate().find_map(|(index, item)| match item {
                PaneItem::Agent(chat) => Some((index, chat.clone())),
                _ => None,
            });
            if let Some((index, chat)) = behind {
                pane.update(cx, |pane, cx| pane.activate(index, window, cx));
                return Some(chat);
            }
        }
        let pane = self.terminal_pane();
        self.spawn_chat(&pane, None, window, cx);
        match pane.read(cx).active_item() {
            Some(PaneItem::Agent(chat)) => Some(chat.clone()),
            _ => None,
        }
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
            Some(PaneItem::Agent(chat)) => chat.update(cx, |chat, cx| chat.open_find(window, cx)),
            // Nothing open to search in: search the folder's files instead.
            None => self.search_files(&SearchFiles, window, cx),
        }
    }

    /// `⌘G` and `⌘⇧G` repeat the search without going back to the bar.
    fn find_again(&mut self, onward: bool, cx: &mut Context<Self>) {
        match self.active_pane.read(cx).active_item().cloned() {
            // In terminals and chats, onward is up toward older messages.
            Some(PaneItem::Terminal(terminal)) => {
                terminal.update(cx, |terminal, cx| terminal.find_step(!onward, cx))
            }
            Some(PaneItem::File(file)) => file.update(cx, |file, cx| file.find_step(onward, cx)),
            Some(PaneItem::Agent(chat)) => chat.update(cx, |chat, cx| chat.find_step(!onward, cx)),
            None => {}
        }
    }

    // ---- bringing back what was closed --------------------------------------

    /// A tab was closed by hand. It keeps running out of sight for a
    /// moment, so `⌘Z` brings it back as it was; after that it is let go,
    /// and remembered the way a window's layout is.
    fn remember_closed(
        &mut self,
        pane: &Entity<Pane>,
        item: &PaneItem,
        index: usize,
        width: Option<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Asked now, while a terminal's agent still runs and can say which
        // chat it has open.
        let chat = match item {
            PaneItem::File(_) => None,
            PaneItem::Terminal(_) | PaneItem::Agent(_) => {
                let mut items = self.tiled_items(cx);
                items.push(item.clone());
                self.chats_among(&items, cx).remove(&item.entity_id())
            }
        };
        let saved = saved_tab(item, chat, width.map(f32::from), cx);
        let id = item.entity_id();
        let let_go = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CLOSED_LIVE_FOR).await;
            let _ = this.update(cx, |this, _| {
                if let Some(closed) = this.closed.iter_mut().find(|closed| closed.id == id) {
                    closed.live = None;
                }
            });
        });
        self.closed.push(ClosedTab {
            id,
            at: Instant::now(),
            pane: pane.clone(),
            index,
            width,
            live: Some(item.clone()),
            saved,
            removed: None,
            _let_go: let_go,
        });
        if self.closed.len() > CLOSED_KEPT {
            self.closed.remove(0);
        }
        undo_close::tab_closed(window.window_handle(), cx);
    }

    /// `⌘Z` with nothing typed to undo brings back the tab closed last, or
    /// leaves it to the app when a window was closed after that.
    fn undo_close(&mut self, _: &UndoClose, window: &mut Window, cx: &mut Context<Self>) {
        let window_closed = undo_close::newest_window(cx);
        let newest = self
            .closed
            .last()
            .is_some_and(|tab| window_closed.is_none_or(|at| tab.at > at));
        let Some(tab) = newest.then(|| self.closed.pop()).flatten() else {
            cx.propagate();
            return;
        };
        self.reopen_tab(tab, window, cx);
        if self.closed.is_empty() {
            undo_close::tabs_used_up(window.window_handle(), cx);
        }
    }

    /// Puts a closed tab back where it was: the very same tab while it is
    /// still running, or else one started again the way it was left.
    fn reopen_tab(&mut self, tab: ClosedTab, window: &mut Window, cx: &mut Context<Self>) {
        let ClosedTab {
            pane,
            index,
            width,
            live,
            saved,
            removed,
            ..
        } = tab;
        // Opened again since, from the files or the chat list: show that.
        if self.show_reopened(&saved, window, cx) {
            return;
        }
        let pane = if self.has_pane(&pane) {
            pane
        } else if let Some(removed) = removed {
            self.put_back_pane(&pane, removed);
            pane
        } else if matches!(saved, SavedTab::File { .. }) {
            self.viewer.clone()
        } else {
            self.terminal_pane()
        };
        // A shell that ended meanwhile is started again instead.
        let live = live.filter(|item| {
            !item
                .as_terminal()
                .is_some_and(|terminal| terminal.read(cx).has_exited())
        });
        match live {
            Some(item) => {
                let id = item.entity_id();
                pane.update(cx, |pane, cx| {
                    pane.insert_item(index, item, window, cx);
                    pane.set_tab_width(id, width, cx);
                });
            }
            None => {
                let opened = pane.read(cx).items().len();
                if matches!(saved, SavedTab::File { .. }) {
                    self.restore_file(&saved, window, cx);
                } else {
                    self.restore_tab(&pane, &saved, window, cx);
                    restore_look(&pane, opened, &saved, cx);
                }
                // It was added at the end, or after the tab showing, and is
                // showing now: it goes back to its old place.
                let added = (pane.read(cx).items().len() > opened)
                    .then(|| pane.read(cx).active_item().map(PaneItem::entity_id))
                    .flatten();
                if let Some(id) = added {
                    pane.update(cx, |pane, cx| pane.move_item(id, index, window, cx));
                }
            }
        }
        if self.has_pane(&pane) {
            self.set_active_pane(&pane, cx);
        }
        self.arrange_pinned_tabs(cx);
        self.sync_open_sessions(cx);
        pane.read(cx).focus_active(window, cx);
        cx.notify();
    }

    /// Shows the tab that has `saved`'s file or chat open, if one was opened
    /// again after it closed. Says whether there was one.
    fn show_reopened(&mut self, saved: &SavedTab, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let found = match saved {
            SavedTab::File { path, .. } => self
                .viewer
                .read(cx)
                .index_of_file(path, cx)
                .map(|index| (self.viewer.clone(), index)),
            SavedTab::Terminal {
                chat: Some(chat), ..
            } => self.panes().into_iter().find_map(|pane| {
                let index = pane.read(cx).index_of_session(&chat.id, cx)?;
                Some((pane, index))
            }),
            SavedTab::Terminal { chat: None, .. } => None,
        };
        let Some((pane, index)) = found else {
            return false;
        };
        pane.update(cx, |pane, cx| pane.activate(index, window, cx));
        self.set_active_pane(&pane, cx);
        cx.notify();
        true
    }

    /// Puts back a pane that closing its last tab removed: exactly where it
    /// was while nothing else in the layout has changed since, or else
    /// beside a pane it was next to.
    fn put_back_pane(&mut self, pane: &Entity<Pane>, removed: RemovedPane) {
        if self.center == removed.after {
            self.center = removed.before;
            return;
        }
        let (beside, direction) = removed
            .beside
            .filter(|(beside, _)| self.center.contains(beside))
            .unwrap_or_else(|| (self.terminal_pane(), Direction::Right));
        self.center
            .split(&beside, pane.clone(), direction, &mut self.next_split_id);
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
        let pane = self.terminal_pane();
        self.split_pane(&pane, Direction::Right, window, cx);
    }

    fn split_down(&mut self, _: &SplitDown, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.terminal_pane();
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
        // The other machine's files are not listed here.
        if self.remote().is_some() {
            return;
        }
        self.sidebar_visible = true;
        self.collapsed[SECTION_FILES] = false;
        // What is selected in the file being read is what to look for, as
        // in VS Code.
        let viewer_focused = self
            .viewer
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx);
        let seed = match self.viewer.read(cx).active_item() {
            Some(PaneItem::File(file)) if viewer_focused => file.read(cx).find_seed(),
            _ => None,
        };
        self.file_tree
            .update(cx, |tree, cx| tree.focus_search(seed, window, cx));
        cx.notify();
    }

    /// `⌘P` drops down a list for going to a file by name, as in VS Code;
    /// pressed again while it is open, it moves down the list.
    fn go_to_file(&mut self, _: &GoToFile, window: &mut Window, cx: &mut Context<Self>) {
        // The other machine's files are not listed here.
        if self.remote().is_some() {
            return;
        }
        if self.quick_open.read(cx).is_open() {
            self.quick_open.update(cx, |list, cx| list.move_down(cx));
            return;
        }
        self.dismiss_item_menu(cx);
        let current = match self.viewer.read(cx).active_item() {
            Some(PaneItem::File(file)) => Some(file.read(cx).path().to_path_buf()),
            _ => None,
        };
        self.quick_open
            .update(cx, |list, cx| list.show(current, window, cx));
    }

    /// `⌃G` in the file viewer, as in VS Code: the `⌘P` list with `:`
    /// typed, to go to a line of the file showing.
    fn go_to_line(&mut self, _: &GoToLine, window: &mut Window, cx: &mut Context<Self>) {
        if self.remote().is_some() {
            return;
        }
        let Some(PaneItem::File(file)) = self.viewer.read(cx).active_item() else {
            return;
        };
        let current = Some(file.read(cx).path().to_path_buf());
        self.dismiss_item_menu(cx);
        self.quick_open
            .update(cx, |list, cx| list.show_typed(current, ":", window, cx));
    }

    /// `⌃⇧G`, as in VS Code: the Git section, with the keyboard in its
    /// message box.
    fn show_git(&mut self, _: &ShowGit, window: &mut Window, cx: &mut Context<Self>) {
        if self.remote().is_some() {
            return;
        }
        self.sidebar_visible = true;
        self.collapsed[SECTION_GIT] = false;
        self.git_panel.update(cx, |panel, cx| {
            panel.refresh(cx);
            panel.focus_message(window, cx);
        });
        cx.notify();
    }

    fn search_chats(&mut self, _: &SearchChats, window: &mut Window, cx: &mut Context<Self>) {
        if self.remote().is_some() {
            return;
        }
        self.sidebar_visible = true;
        self.collapsed[SECTION_CHATS] = false;
        window.focus(&self.sessions.focus_handle(cx));
        cx.notify();
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        scale::apply(window);
        let center = self.render_node(&self.center, cx);
        div()
            .id("workspace")
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg_app())
            .text_color(theme::text())
            .text_size(theme::ui_text_size())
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
            .on_action(cx.listener(Self::new_chat))
            .on_action(cx.listener(Self::add_to_chat))
            .on_action(cx.listener(|this, _: &ZoomTabIn, _, cx| this.zoom(ZoomChange::In, cx)))
            .on_action(cx.listener(|this, _: &ZoomTabOut, _, cx| this.zoom(ZoomChange::Out, cx)))
            .on_action(cx.listener(|this, _: &ResetTabZoom, _, cx| this.zoom(ZoomChange::Reset, cx)))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::undo_close))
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
            .on_action(cx.listener(Self::show_git))
            .on_action(cx.listener(Self::go_to_file))
            .on_action(cx.listener(Self::go_to_line))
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
                    let width = (width / scale::get()).clamp(SIDEBAR_MIN, SIDEBAR_MAX);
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
                    .child(self.render_panes(center, cx))
                    // Over the sidebar and panes, below the title bar.
                    .children(self.summary_panel.clone())
                    .child(self.quick_open.clone()),
            )
            .children(self.render_item_menu(cx))
            // Files drawn as pages show once everything else is drawn.
            .child(web_view::frame_end())
    }
}

/// How tab `item` is remembered so it can be started again: `chat` is the
/// chat it has open, if that is known, and `width` the width its tab was
/// dragged to, at the normal size.
fn saved_tab(item: &PaneItem, chat: Option<SavedChat>, width: Option<f32>, cx: &App) -> SavedTab {
    let zoom = item.zoom(cx).filter(|zoom| !is_normal_zoom(*zoom));
    match item {
        PaneItem::Terminal(terminal) => SavedTab::Terminal {
            cwd: terminal.read(cx).cwd(),
            chat,
            view: None,
            model: None,
            effort: None,
            width,
            zoom,
        },
        PaneItem::Agent(view) => SavedTab::Terminal {
            cwd: view.read(cx).cwd(),
            chat,
            view: Some(view.read(cx).agent),
            model: view.read(cx).picked_model().map(str::to_owned),
            effort: view.read(cx).picked_effort().map(str::to_owned),
            width,
            zoom,
        },
        PaneItem::File(file) => SavedTab::File {
            path: file.read(cx).path().to_path_buf(),
            width,
            zoom,
        },
    }
}

/// Gives a tab just restored into `pane` the width and zoom it was left
/// with. `opened` is how many tabs the pane had before, so a tab that did
/// not come back (a file may have gone) changes nothing; one that did is
/// the one showing.
fn restore_look(pane: &Entity<Pane>, opened: usize, tab: &SavedTab, cx: &mut App) {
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
                // Saved at the normal size, as the pane keeps it.
                pane.set_tab_width(item.entity_id(), Some(gpui::px(width)), cx);
            }
        }
    });
}

/// The tab `item` as the summary over its pane describes it, with the chat
/// it shows or runs, if that is known.
fn summary_tab(item: &PaneItem, chat: Option<Session>, cx: &App) -> TabEntry {
    match item {
        PaneItem::Terminal(terminal) => {
            let terminal = terminal.read(cx);
            TabEntry {
                agent: terminal.agent,
                title: terminal.title(),
                cwd: terminal.cwd(),
                process: terminal.process_label(),
                status: terminal.status(),
                chat,
                file: None,
            }
        }
        PaneItem::Agent(view) => {
            let view = view.read(cx);
            TabEntry {
                agent: Some(view.agent),
                title: view.title(),
                cwd: view.cwd(),
                process: String::new(),
                status: view.status(),
                chat,
                file: None,
            }
        }
        PaneItem::File(file) => {
            let file = file.read(cx);
            let path = file.path().to_path_buf();
            TabEntry {
                agent: None,
                title: file.title().to_string(),
                cwd: path.parent().map(Path::to_path_buf).unwrap_or_default(),
                process: String::new(),
                status: Status::Idle,
                chat: None,
                file: Some(path),
            }
        }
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

/// What a terminal on this machine runs to sign an agent in with
/// `command`: the tab closes once it has, and is left open on a shell if it
/// could not, so why can be read.
fn sign_in_here(command: &str) -> String {
    match shell::Kind::of(&shell::program()) {
        // Windows PowerShell has no `&&`.
        shell::Kind::PowerShell => format!("{command}; if ($?) {{ exit }}"),
        shell::Kind::Posix | shell::Kind::Cmd => format!("{command} && exit"),
    }
}

fn window_title(place: &Place) -> String {
    let name = match place {
        Place::Folder(root) => root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        Place::Ssh(target) => Some(target.destination().to_string()),
    };
    match name {
        Some(name) => format!("{name} — Nexus"),
        None => "Nexus".to_string(),
    }
}
