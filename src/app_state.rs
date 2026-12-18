//! What Nexus remembers between launches: the theme, the workspaces that
//! have been opened, and how each one was laid out.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use gpui::{AnyWindowHandle, Global};
use serde::{Deserialize, Serialize};

use crate::sessions::{now_secs, Agent};
use crate::ssh::SshTarget;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedChat {
    pub agent: Agent,
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedTab {
    Terminal {
        cwd: PathBuf,
        /// The chat to resume in this terminal, if it was running one.
        #[serde(default)]
        chat: Option<SavedChat>,
        /// The agent, when the tab showed its chat as a page rather than in
        /// a terminal. Builds that predate the page ignore it and resume the
        /// chat in a terminal.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<Agent>,
        /// The model picked for the chat shown as a page, if one was.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// How hard that model was picked to think, if a level was.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        /// The width the tab was dragged to, in pixels, if it was.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<f32>,
        /// The tab's zoom, when it is not the normal size.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zoom: Option<f32>,
    },
    File {
        path: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zoom: Option<f32>,
    },
}

impl SavedTab {
    /// The width the tab was dragged to and its zoom, where they were set.
    pub fn look(&self) -> (Option<f32>, Option<f32>) {
        match self {
            SavedTab::Terminal { width, zoom, .. } | SavedTab::File { width, zoom, .. } => {
                (*width, *zoom)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedAxis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedNode {
    Pane {
        tabs: Vec<SavedTab>,
        active: usize,
    },
    Split {
        axis: SavedAxis,
        sizes: Vec<f32>,
        children: Vec<SavedNode>,
    },
}

impl SavedNode {
    fn count(&self, terminals: &mut usize, files: &mut usize) {
        match self {
            SavedNode::Pane { tabs, .. } => {
                for tab in tabs {
                    match tab {
                        SavedTab::Terminal { .. } => *terminals += 1,
                        SavedTab::File { .. } => *files += 1,
                    }
                }
            }
            SavedNode::Split { children, .. } => {
                for child in children {
                    child.count(terminals, files);
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedLayout {
    pub sidebar_width: f32,
    pub sidebar_visible: bool,
    pub collapsed: [bool; 3],
    /// The share of the height Files and Chats divide that goes to Files.
    #[serde(default = "even_share")]
    pub files_share: f32,
    /// Whether the Git section is folded away. Layouts from before it had
    /// one show it open.
    #[serde(default)]
    pub git_collapsed: bool,
    /// The share of the height Files, Git and Chats divide that goes to
    /// Git; Files and Chats divide the rest by `files_share`.
    #[serde(default = "git_share")]
    pub git_share: f32,
    /// The terminals and chats. Layouts saved before the file viewer may
    /// have files here too.
    pub tree: SavedNode,
    /// Index of the active pane, counting panes left to right, top to bottom.
    pub active_pane: usize,
    /// The files open in the file viewer, between the sidebar and the panes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<SavedTab>,
    /// Which of those files is showing.
    #[serde(default)]
    pub active_file: usize,
    /// The share of the width beside the sidebar the file viewer takes.
    #[serde(default = "third")]
    pub viewer_share: f32,
}

fn even_share() -> f32 {
    0.5
}

fn third() -> f32 {
    1. / 3.
}

fn git_share() -> f32 {
    1. / 3.
}

impl SavedLayout {
    /// `(terminals, files)` open in this layout.
    pub fn counts(&self) -> (usize, usize) {
        let (mut terminals, mut files) = (0, 0);
        self.tree.count(&mut terminals, &mut files);
        (terminals, files + self.files.len())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceRecord {
    pub root: PathBuf,
    /// Seconds since the Unix epoch.
    pub last_opened: u64,
    #[serde(default)]
    pub layout: Option<SavedLayout>,
}

impl WorkspaceRecord {
    pub fn name(&self) -> String {
        self.root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.root.to_string_lossy().into_owned())
    }
}

/// What a window is on: a folder on this machine, or a machine reached
/// over SSH.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    Folder(PathBuf),
    Ssh(SshTarget),
}

/// A machine reached over SSH that has had a window of its own.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HostRecord {
    pub target: SshTarget,
    /// Seconds since the Unix epoch.
    pub last_opened: u64,
    #[serde(default)]
    pub layout: Option<SavedLayout>,
}

/// The chats the user has marked, by chat id. They apply in every window.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatMarks {
    /// Kept at the top of the chat list.
    #[serde(default)]
    pub pinned: BTreeSet<String>,
    /// Saved to come back to; the list can be narrowed to these.
    #[serde(default)]
    pub bookmarked: BTreeSet<String>,
}

impl ChatMarks {
    /// Adds `id` to `set` or removes it. Returns true if anything changed.
    fn set(set: &mut BTreeSet<String>, id: &str, on: bool) -> bool {
        if on {
            set.insert(id.to_string())
        } else {
            set.remove(id)
        }
    }
}

/// A model picked for chats, and the agent that runs it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatModel {
    pub agent: Agent,
    pub model: String,
    /// How hard it was picked to think, if a level was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AppState {
    #[serde(default)]
    pub theme: Option<String>,
    /// How big everything is drawn, when it is not the normal size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f32>,
    /// The model last picked for a chat, which new chats start on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_model: Option<ChatModel>,
    #[serde(default)]
    pub chats: ChatMarks,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceRecord>,
    /// Workspaces whose windows are open, reopened on the next launch.
    #[serde(default)]
    pub open: Vec<PathBuf>,
    /// Machines reached over SSH that have had a window. They are kept
    /// apart from `workspaces`, which builds from before them read as
    /// folders.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<HostRecord>,
    /// The machines whose windows are open, reopened on the next launch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_hosts: Vec<SshTarget>,
    /// The single folder remembered by early versions.
    #[serde(default, skip_serializing)]
    root: Option<PathBuf>,
}

impl AppState {
    fn parse(bytes: &[u8]) -> Self {
        let mut state: AppState = serde_json::from_slice(bytes).unwrap_or_default();
        if let Some(root) = state.root.take() {
            if state.workspaces.is_empty() {
                state.workspaces.push(WorkspaceRecord {
                    root,
                    last_opened: 0,
                    layout: None,
                });
            }
        }
        // A machine with nowhere to connect to could not be reopened.
        state.hosts.retain(|host| host.target.is_valid());
        state.open_hosts.retain(SshTarget::is_valid);
        state
    }

    /// Known workspaces, most recently opened first.
    pub fn recent(&self) -> Vec<WorkspaceRecord> {
        let mut recent = self.workspaces.clone();
        recent.sort_by(|a, b| {
            b.last_opened
                .cmp(&a.last_opened)
                .then_with(|| a.root.cmp(&b.root))
        });
        recent
    }

    /// Machines that have had a window, most recently opened first.
    pub fn recent_hosts(&self) -> Vec<HostRecord> {
        let mut recent = self.hosts.clone();
        recent.sort_by(|a, b| {
            b.last_opened
                .cmp(&a.last_opened)
                .then_with(|| a.target.command().cmp(&b.target.command()))
        });
        recent
    }

    pub fn layout_for(&self, place: &Place) -> Option<SavedLayout> {
        match place {
            Place::Folder(root) => self
                .workspaces
                .iter()
                .find(|record| record.root == *root)
                .and_then(|record| record.layout.clone()),
            Place::Ssh(target) => self
                .hosts
                .iter()
                .find(|record| record.target == *target)
                .and_then(|record| record.layout.clone()),
        }
    }

    fn record_mut(&mut self, root: &Path) -> &mut WorkspaceRecord {
        let index = match self.workspaces.iter().position(|r| r.root == root) {
            Some(index) => index,
            None => {
                self.workspaces.push(WorkspaceRecord {
                    root: root.to_path_buf(),
                    last_opened: 0,
                    layout: None,
                });
                self.workspaces.len() - 1
            }
        };
        &mut self.workspaces[index]
    }

    /// What had a window open, folders first, leaving out the folders
    /// `exists` says are gone.
    fn reopen_list(&self, exists: impl Fn(&Path) -> bool) -> Vec<Place> {
        let folders = self.open.iter().filter(|root| exists(root));
        folders
            .cloned()
            .map(Place::Folder)
            .chain(self.open_hosts.iter().cloned().map(Place::Ssh))
            .collect()
    }

    fn host_mut(&mut self, target: &SshTarget) -> &mut HostRecord {
        let index = match self.hosts.iter().position(|r| r.target == *target) {
            Some(index) => index,
            None => {
                self.hosts.push(HostRecord {
                    target: target.clone(),
                    last_opened: 0,
                    layout: None,
                });
                self.hosts.len() - 1
            }
        };
        &mut self.hosts[index]
    }

    /// When `place` was last opened and how it was laid out, starting a
    /// record of it if there is none.
    fn memory_mut(&mut self, place: &Place) -> (&mut u64, &mut Option<SavedLayout>) {
        match place {
            Place::Folder(root) => {
                let record = self.record_mut(root);
                (&mut record.last_opened, &mut record.layout)
            }
            Place::Ssh(target) => {
                let record = self.host_mut(target);
                (&mut record.last_opened, &mut record.layout)
            }
        }
    }

    fn mark_opened(&mut self, place: &Place, now: u64) {
        *self.memory_mut(place).0 = now;
        match place {
            Place::Folder(root) => {
                if !self.open.contains(root) {
                    self.open.push(root.clone());
                }
            }
            Place::Ssh(target) => {
                if !self.open_hosts.contains(target) {
                    self.open_hosts.push(target.clone());
                }
            }
        }
    }

    fn mark_closed(&mut self, place: &Place) {
        match place {
            Place::Folder(root) => self.open.retain(|open| open != root),
            Place::Ssh(target) => self.open_hosts.retain(|open| open != target),
        }
    }

    /// Returns true when the stored layout actually changed.
    fn set_layout(&mut self, place: &Place, layout: SavedLayout) -> bool {
        let saved = self.memory_mut(place).1;
        if saved.as_ref() == Some(&layout) {
            return false;
        }
        *saved = Some(layout);
        true
    }

    fn forget(&mut self, place: &Place) {
        match place {
            Place::Folder(root) => self.workspaces.retain(|record| record.root != *root),
            Place::Ssh(target) => self.hosts.retain(|record| record.target != *target),
        }
        self.mark_closed(place);
    }
}

/// The app-wide store: persisted state plus which window shows which workspace.
pub struct Store {
    state: AppState,
    path: Option<PathBuf>,
    windows: HashMap<Place, AnyWindowHandle>,
}

impl Global for Store {}

/// Where remembered windows are kept. `NEXUS_STATE_FILE` points the app at
/// a different file, so scripted runs never touch the real one.
pub fn state_path() -> Option<PathBuf> {
    std::env::var_os("NEXUS_STATE_FILE")
        .map(PathBuf::from)
        .or_else(|| Some(crate::platform::data_dir()?.join("state.json")))
}

impl Store {
    pub fn load() -> Self {
        let path = state_path();
        let state = path
            .as_deref()
            .and_then(|path| fs::read(path).ok())
            .map(|bytes| AppState::parse(&bytes))
            .unwrap_or_default();
        Self {
            state,
            path,
            windows: HashMap::new(),
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(&self.state) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, bytes).is_ok() {
                let _ = fs::rename(tmp, path);
            }
        }
    }

    pub fn theme(&self) -> Option<&str> {
        self.state.theme.as_deref()
    }

    pub fn set_theme(&mut self, name: &str) {
        if self.state.theme.as_deref() != Some(name) {
            self.state.theme = Some(name.to_string());
            self.save();
        }
    }

    /// How big everything is drawn, if not the normal size.
    pub fn scale(&self) -> Option<f32> {
        self.state.scale
    }

    pub fn set_scale(&mut self, scale: Option<f32>) {
        if self.state.scale != scale {
            self.state.scale = scale;
            self.save();
        }
    }

    /// The model new chats start on, and the agent that runs it: the one
    /// last picked, if one was.
    pub fn chat_model(&self) -> Option<(Agent, &str)> {
        self.state
            .chat_model
            .as_ref()
            .map(|chosen| (chosen.agent, chosen.model.as_str()))
    }

    /// How hard new chats' model thinks: the level last picked with it,
    /// if one was.
    pub fn chat_effort(&self) -> Option<&str> {
        self.state.chat_model.as_ref().and_then(|chosen| chosen.effort.as_deref())
    }

    pub fn set_chat_model(&mut self, agent: Agent, model: &str, effort: Option<&str>) {
        if self.chat_model() != Some((agent, model)) || self.chat_effort() != effort {
            self.state.chat_model = Some(ChatModel {
                agent,
                model: model.to_string(),
                effort: effort.map(str::to_owned),
            });
            self.save();
        }
    }

    pub fn recent(&self) -> Vec<WorkspaceRecord> {
        self.state.recent()
    }

    pub fn chat_marks(&self) -> &ChatMarks {
        &self.state.chats
    }

    pub fn set_chat_pinned(&mut self, id: &str, pinned: bool) {
        if ChatMarks::set(&mut self.state.chats.pinned, id, pinned) {
            self.save();
        }
    }

    pub fn set_chat_bookmarked(&mut self, id: &str, bookmarked: bool) {
        if ChatMarks::set(&mut self.state.chats.bookmarked, id, bookmarked) {
            self.save();
        }
    }

    /// Machines that have had a window, most recently opened first.
    pub fn recent_hosts(&self) -> Vec<HostRecord> {
        self.state.recent_hosts()
    }

    /// What was open when the app last ran: the folders that still exist,
    /// then the machines.
    pub fn reopen_list(&self) -> Vec<Place> {
        self.state.reopen_list(|root| root.is_dir())
    }

    pub fn layout_for(&self, place: &Place) -> Option<SavedLayout> {
        self.state.layout_for(place)
    }

    pub fn window_for(&self, place: &Place) -> Option<AnyWindowHandle> {
        self.windows.get(place).copied()
    }

    pub fn workspace_opened(&mut self, place: &Place, window: AnyWindowHandle) {
        self.windows.insert(place.clone(), window);
        self.state.mark_opened(place, now_secs());
        self.save();
    }

    /// The user closed this workspace's window.
    pub fn workspace_closed(&mut self, place: &Place) {
        self.windows.remove(place);
        self.state.mark_closed(place);
        self.save();
    }

    pub fn save_layout(&mut self, place: &Place, layout: SavedLayout) {
        if self.state.set_layout(place, layout) {
            self.save();
        }
    }

    pub fn forget(&mut self, place: &Place) {
        self.state.forget(place);
        self.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> SavedLayout {
        SavedLayout {
            sidebar_width: 300.,
            sidebar_visible: true,
            collapsed: [false, true, false],
            files_share: 0.3,
            git_collapsed: true,
            git_share: 0.2,
            tree: SavedNode::Split {
                axis: SavedAxis::Horizontal,
                sizes: vec![0.4, 0.6],
                children: vec![
                    SavedNode::Pane {
                        tabs: vec![
                            SavedTab::Terminal {
                                cwd: "/work/app".into(),
                                chat: Some(SavedChat {
                                    agent: Agent::Claude,
                                    id: "abc".into(),
                                    title: "Fix login".into(),
                                }),
                                view: None,
                                model: None,
                                effort: None,
                                width: Some(320.),
                                zoom: Some(1.25),
                            },
                            SavedTab::Terminal {
                                cwd: "/work/app/web".into(),
                                chat: None,
                                view: None,
                                model: None,
                                effort: None,
                                width: None,
                                zoom: None,
                            },
                            SavedTab::Terminal {
                                cwd: "/work/app".into(),
                                chat: Some(SavedChat {
                                    agent: Agent::Codex,
                                    id: "019a".into(),
                                    title: "Speed up tests".into(),
                                }),
                                view: Some(Agent::Codex),
                                model: Some("gpt-6.2-sol".into()),
                                effort: Some("max".into()),
                                width: None,
                                zoom: None,
                            },
                        ],
                        active: 1,
                    },
                    SavedNode::Pane {
                        tabs: vec![SavedTab::File {
                            path: "/work/app/src/main.rs".into(),
                            width: Some(180.),
                            zoom: Some(0.9),
                        }],
                        active: 0,
                    },
                ],
            },
            active_pane: 1,
            files: vec![
                SavedTab::File {
                    path: "/work/app/README.md".into(),
                    width: None,
                    zoom: None,
                },
                SavedTab::File {
                    path: "/work/app/src/lib.rs".into(),
                    width: None,
                    zoom: Some(1.1),
                },
            ],
            active_file: 1,
            viewer_share: 0.4,
        }
    }

    fn folder(path: &str) -> Place {
        Place::Folder(path.into())
    }

    fn machine(text: &str) -> Place {
        Place::Ssh(SshTarget::parse(text).expect("a machine"))
    }

    #[test]
    fn layouts_survive_a_round_trip() {
        let mut state = AppState::default();
        state.mark_opened(&folder("/work/app"), 10);
        assert!(state.set_layout(&folder("/work/app"), layout()));
        assert!(
            !state.set_layout(&folder("/work/app"), layout()),
            "unchanged"
        );
        state.theme = Some("Nord".into());
        state.scale = Some(1.25);
        state.chat_model = Some(ChatModel {
            agent: Agent::Codex,
            model: "gpt-6.2-astra".into(),
            effort: Some("high".into()),
        });
        assert!(ChatMarks::set(&mut state.chats.pinned, "abc", true));
        assert!(ChatMarks::set(&mut state.chats.bookmarked, "abc", true));
        assert!(ChatMarks::set(&mut state.chats.bookmarked, "def", true));
        assert!(!ChatMarks::set(&mut state.chats.bookmarked, "def", true));
        assert!(ChatMarks::set(&mut state.chats.bookmarked, "def", false));
        assert!(!ChatMarks::set(&mut state.chats.bookmarked, "def", false));

        let bytes = serde_json::to_vec(&state).unwrap();
        let restored = AppState::parse(&bytes);
        assert_eq!(restored, state);
        assert!(restored.chats.pinned.contains("abc"));
        assert_eq!(restored.chats.bookmarked.len(), 1);
        assert_eq!(restored.layout_for(&folder("/work/app")), Some(layout()));
        // Files in the viewer count, as do those an older layout kept
        // among the panes.
        assert_eq!(layout().counts(), (3, 3));
    }

    #[test]
    fn recents_are_newest_first_and_track_open_windows() {
        let mut state = AppState::default();
        state.mark_opened(&folder("/a"), 5);
        state.mark_opened(&folder("/b"), 9);
        state.mark_opened(&folder("/a"), 12);
        let names: Vec<String> = state.recent().iter().map(|r| r.name()).collect();
        assert_eq!(names, vec!["a", "b"]);
        assert_eq!(state.open, vec![PathBuf::from("/a"), PathBuf::from("/b")]);

        state.mark_closed(&folder("/a"));
        assert_eq!(state.open, vec![PathBuf::from("/b")]);
        assert_eq!(state.workspaces.len(), 2, "closing keeps the record");

        state.forget(&folder("/b"));
        assert!(state.open.is_empty());
        assert_eq!(state.workspaces.len(), 1);
    }

    #[test]
    fn machines_are_remembered_beside_folders() {
        let mut state = AppState::default();
        state.mark_opened(&folder("/a"), 5);
        state.mark_opened(&machine("render-dev"), 7);
        state.mark_opened(&machine("-p 2222 me@10.0.0.5"), 9);
        state.mark_opened(&machine("render-dev"), 11);
        assert!(state.set_layout(&machine("render-dev"), layout()));
        assert!(!state.set_layout(&machine("render-dev"), layout()));
        // A machine's window is its own, whatever folders are open.
        assert_eq!(state.workspaces.len(), 1);
        assert_eq!(state.layout_for(&folder("/a")), None);
        let commands: Vec<String> = state
            .recent_hosts()
            .iter()
            .map(|record| record.target.command())
            .collect();
        assert_eq!(commands, ["ssh render-dev", "ssh -p 2222 me@10.0.0.5"]);

        let restored = AppState::parse(&serde_json::to_vec(&state).unwrap());
        assert_eq!(restored, state);
        assert_eq!(restored.layout_for(&machine("render-dev")), Some(layout()));
        // What was open comes back, but for folders that have gone.
        assert_eq!(
            restored.reopen_list(|_| true),
            [folder("/a"), machine("render-dev"), machine("-p 2222 me@10.0.0.5")]
        );
        assert_eq!(restored.reopen_list(|_| false).len(), 2);

        state.mark_closed(&machine("render-dev"));
        assert_eq!(state.reopen_list(|_| true).len(), 2);
        assert_eq!(state.hosts.len(), 2, "closing keeps the record");
        state.forget(&machine("-p 2222 me@10.0.0.5"));
        assert_eq!(state.reopen_list(|_| true), [folder("/a")]);
        assert_eq!(state.hosts.len(), 1);

        // A state with no machines is written as it was before them, and a
        // saved machine with nowhere to connect to is dropped.
        let plain = serde_json::to_string(&AppState::default()).unwrap();
        assert!(!plain.contains("hosts"), "{plain}");
        let state = AppState::parse(
            br#"{"hosts": [{"target": ["-p", "22"], "last_opened": 1},
                           {"target": ["box"], "last_opened": 2}],
                 "open_hosts": [["-v"], ["box"]]}"#,
        );
        assert_eq!(state.reopen_list(|_| true), [machine("box")]);
        assert_eq!(state.hosts.len(), 1);
    }

    #[test]
    fn reads_the_old_single_folder_format_and_tolerates_garbage() {
        let state = AppState::parse(br#"{"root": "/old/project"}"#);
        assert_eq!(state.workspaces.len(), 1);
        assert_eq!(state.workspaces[0].root, PathBuf::from("/old/project"));
        assert_eq!(AppState::parse(b"not json"), AppState::default());
        // A layout saved before the sidebar's sections could be resized.
        let state = AppState::parse(
            br#"{"workspaces": [{"root": "/a", "last_opened": 1, "layout": {
                "sidebar_width": 280.0, "sidebar_visible": true,
                "collapsed": [false, false, false],
                "tree": {"kind": "pane", "tabs": [], "active": 0}, "active_pane": 0}}]}"#,
        );
        let layout = state.layout_for(&folder("/a")).expect("layout");
        assert_eq!(layout.files_share, 0.5);
        // ... and before the Git section: it shows, as a third.
        assert!(!layout.git_collapsed);
        assert!((layout.git_share - 1. / 3.).abs() < 1e-6);
        // ... and one saved before the file viewer: no files in it, and it
        // takes its usual third.
        assert!(layout.files.is_empty());
        assert_eq!(layout.active_file, 0);
        assert!((layout.viewer_share - 1. / 3.).abs() < 1e-6);
        // Unknown fields from a newer version are ignored.
        let state = AppState::parse(br#"{"theme": "Nord", "future": 1}"#);
        assert_eq!(state.theme.as_deref(), Some("Nord"));
        // A file from before the app could be scaled draws at the normal
        // size, and the normal size is not written.
        assert_eq!(state.scale, None);
        assert!(!serde_json::to_string(&state).unwrap().contains("scale"));
    }

    #[test]
    fn terminal_tabs_saved_before_chat_pages_read_as_terminals() {
        let tab: SavedTab = serde_json::from_str(r#"{"kind": "terminal", "cwd": "/a"}"#).unwrap();
        assert_eq!(
            tab,
            SavedTab::Terminal {
                cwd: "/a".into(),
                chat: None,
                view: None,
                model: None,
                effort: None,
                width: None,
                zoom: None,
            }
        );
        // A plain terminal is written as before, without the new fields.
        let written = serde_json::to_string(&tab).unwrap();
        for field in ["view", "model", "effort", "width", "zoom"] {
            assert!(!written.contains(field), "{written}");
        }
    }
}
