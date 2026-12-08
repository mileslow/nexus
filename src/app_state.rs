//! What Nexus remembers between launches: the theme, the workspaces that
//! have been opened, and how each one was laid out.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use gpui::{AnyWindowHandle, Global};
use serde::{Deserialize, Serialize};

use crate::sessions::{now_secs, Agent};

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

    pub fn layout_for(&self, root: &Path) -> Option<SavedLayout> {
        self.workspaces
            .iter()
            .find(|record| record.root == root)
            .and_then(|record| record.layout.clone())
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

    fn mark_opened(&mut self, root: &Path, now: u64) {
        self.record_mut(root).last_opened = now;
        if !self.open.iter().any(|open| open == root) {
            self.open.push(root.to_path_buf());
        }
    }

    fn mark_closed(&mut self, root: &Path) {
        self.open.retain(|open| open != root);
    }

    /// Returns true when the stored layout actually changed.
    fn set_layout(&mut self, root: &Path, layout: SavedLayout) -> bool {
        let record = self.record_mut(root);
        if record.layout.as_ref() == Some(&layout) {
            return false;
        }
        record.layout = Some(layout);
        true
    }

    fn forget(&mut self, root: &Path) {
        self.workspaces.retain(|record| record.root != root);
        self.open.retain(|open| open != root);
    }
}

/// The app-wide store: persisted state plus which window shows which workspace.
pub struct Store {
    state: AppState,
    path: Option<PathBuf>,
    windows: HashMap<PathBuf, AnyWindowHandle>,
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

    /// Workspaces that were open when the app last ran and still exist.
    pub fn reopen_list(&self) -> Vec<PathBuf> {
        self.state
            .open
            .iter()
            .filter(|root| root.is_dir())
            .cloned()
            .collect()
    }

    pub fn layout_for(&self, root: &Path) -> Option<SavedLayout> {
        self.state.layout_for(root)
    }

    pub fn window_for(&self, root: &Path) -> Option<AnyWindowHandle> {
        self.windows.get(root).copied()
    }

    pub fn workspace_opened(&mut self, root: &Path, window: AnyWindowHandle) {
        self.windows.insert(root.to_path_buf(), window);
        self.state.mark_opened(root, now_secs());
        self.save();
    }

    /// The user closed this workspace's window.
    pub fn workspace_closed(&mut self, root: &Path) {
        self.windows.remove(root);
        self.state.mark_closed(root);
        self.save();
    }

    pub fn save_layout(&mut self, root: &Path, layout: SavedLayout) {
        if self.state.set_layout(root, layout) {
            self.save();
        }
    }

    pub fn forget(&mut self, root: &Path) {
        self.state.forget(root);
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

    #[test]
    fn layouts_survive_a_round_trip() {
        let mut state = AppState::default();
        state.mark_opened(Path::new("/work/app"), 10);
        assert!(state.set_layout(Path::new("/work/app"), layout()));
        assert!(
            !state.set_layout(Path::new("/work/app"), layout()),
            "unchanged"
        );
        state.theme = Some("Nord".into());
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
        assert_eq!(restored.layout_for(Path::new("/work/app")), Some(layout()));
        // Files in the viewer count, as do those an older layout kept
        // among the panes.
        assert_eq!(layout().counts(), (3, 3));
    }

    #[test]
    fn recents_are_newest_first_and_track_open_windows() {
        let mut state = AppState::default();
        state.mark_opened(Path::new("/a"), 5);
        state.mark_opened(Path::new("/b"), 9);
        state.mark_opened(Path::new("/a"), 12);
        let names: Vec<String> = state.recent().iter().map(|r| r.name()).collect();
        assert_eq!(names, vec!["a", "b"]);
        assert_eq!(state.open, vec![PathBuf::from("/a"), PathBuf::from("/b")]);

        state.mark_closed(Path::new("/a"));
        assert_eq!(state.open, vec![PathBuf::from("/b")]);
        assert_eq!(state.workspaces.len(), 2, "closing keeps the record");

        state.forget(Path::new("/b"));
        assert!(state.open.is_empty());
        assert_eq!(state.workspaces.len(), 1);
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
        let layout = state.layout_for(Path::new("/a")).expect("layout");
        assert_eq!(layout.files_share, 0.5);
        // ... and one saved before the file viewer: no files in it, and it
        // takes its usual third.
        assert!(layout.files.is_empty());
        assert_eq!(layout.active_file, 0);
        assert!((layout.viewer_share - 1. / 3.).abs() < 1e-6);
        // Unknown fields from a newer version are ignored.
        let state = AppState::parse(br#"{"theme": "Nord", "future": 1}"#);
        assert_eq!(state.theme.as_deref(), Some("Nord"));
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
