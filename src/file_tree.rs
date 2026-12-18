//! The file explorer: a lazily loaded, virtualized directory tree, and a
//! search box that finds files by name and lines by their text, as VS
//! Code's search panel does: matched by case, by whole word or as a regular
//! expression, kept to the files to include and exclude, and with what it
//! found replaced across the files.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui::{
    div, prelude::*, uniform_list, AnyElement, App, Context, Entity, EventEmitter, FocusHandle,
    Focusable, HighlightStyle, KeyBinding, MouseButton, MouseDownEvent, Pixels, Point, Rgba,
    ScrollStrategy, SharedString, StrikethroughStyle, StyledText, Task, UniformListScrollHandle,
    Window,
};

use crate::agent::view::TextTip;
use crate::assets::icon;
use crate::file_search::{self, Indexed, LineHit, PathFilter, Stamp, Unreplaced};
use crate::find::{
    self, FindOptions, Matcher, ReplaceAll, ToggleMatchCase, ToggleRegex, ToggleWholeWord,
};
use crate::platform::keys;
use crate::scale::px;
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme;

const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// A list of the folder's files older than this is read again.
const INDEX_LIFETIME: Duration = Duration::from_secs(10);
/// How long typing must pause before the files' text is searched.
const TEXT_SEARCH_DELAY: Duration = Duration::from_millis(140);
const MAX_NAME_HITS: usize = 50;

/// Directories that are usually generated; shown dimmed.
const NOISY_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "__pycache__",
    "vendor",
];

/// The keys of VS Code's search panel, while its box has the keyboard.
pub fn bind_keys(cx: &mut App) {
    let ctx = Some("FileSearch");
    cx.bind_keys([
        KeyBinding::new(keys("alt-cmd-c", "alt-c"), ToggleMatchCase, ctx),
        KeyBinding::new(keys("alt-cmd-w", "alt-w"), ToggleWholeWord, ctx),
        KeyBinding::new(keys("alt-cmd-r", "alt-r"), ToggleRegex, ctx),
        KeyBinding::new(keys("alt-cmd-enter", "ctrl-alt-enter"), ReplaceAll, ctx),
    ]);
}

pub enum FileTreeEvent {
    /// Open a file, at a line (counted from 1) when one was picked.
    OpenFile(PathBuf, Option<u32>),
    /// Escape pressed in an empty search box: hand focus back to the panes.
    Dismissed,
    /// A file or folder was right-clicked.
    Menu {
        position: Point<Pixels>,
        path: PathBuf,
    },
}

/// A row of search results.
#[derive(Debug, PartialEq)]
enum Hit {
    /// The heading over the files found by name.
    Heading(SharedString),
    /// The heading over the lines found, with what they add up to.
    Text {
        results: usize,
        files: usize,
        capped: bool,
    },
    /// A file found by its name.
    File(usize),
    /// A file whose lines found follow, unless they are folded away.
    Group {
        file: usize,
        count: usize,
        collapsed: bool,
    },
    /// A line found, by its place among them.
    Line(usize),
}

impl Hit {
    /// Whether the row can be picked.
    fn opens(&self) -> bool {
        matches!(self, Hit::File(_) | Hit::Line(_))
    }
}

/// The lines found in one file: which of them, and how many matches.
#[derive(Debug, PartialEq)]
struct Group {
    file: usize,
    lines: Range<usize>,
    count: usize,
}

/// Gathers lines that come grouped by file into their files.
fn group_lines(lines: &[LineHit]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        match groups.last_mut() {
            Some(group) if group.file == line.file => {
                group.lines.end = index + 1;
                group.count += line.count;
            }
            _ => groups.push(Group {
                file: line.file,
                lines: index..index + 1,
                count: line.count,
            }),
        }
    }
    groups
}

/// Lays out the rows for what a search found. `lines` come grouped by file;
/// those of a file `collapsed` says is folded are left out.
fn result_rows(
    names: &[usize],
    lines: &[LineHit],
    collapsed: impl Fn(usize) -> bool,
    capped: bool,
) -> Vec<Hit> {
    let mut rows = Vec::new();
    if !names.is_empty() {
        rows.push(Hit::Heading("FILES".into()));
        rows.extend(names.iter().map(|&file| Hit::File(file)));
    }
    if lines.is_empty() {
        return rows;
    }
    let groups = group_lines(lines);
    rows.push(Hit::Text {
        results: groups.iter().map(|group| group.count).sum(),
        files: groups.len(),
        capped,
    });
    for group in groups {
        let collapsed = collapsed(group.file);
        rows.push(Hit::Group {
            file: group.file,
            count: group.count,
            collapsed,
        });
        if !collapsed {
            rows.extend(group.lines.map(Hit::Line));
        }
    }
    rows
}

/// "1 file", "3 files".
fn plural(count: usize, one: &str) -> String {
    if count == 1 {
        format!("{count} {one}")
    } else {
        format!("{count} {one}s")
    }
}

/// What replacing across files did: how many matches it replaced in how
/// many files, and the files it left alone, as changed since the search
/// or as ones it could not write.
fn replace_summary(replaced: usize, files: usize, changed: usize, failed: usize) -> String {
    let mut summary = if replaced == 0 {
        "Nothing was replaced".to_string()
    } else {
        format!("Replaced {replaced} in {}", plural(files, "file"))
    };
    if changed > 0 {
        summary.push_str(&format!(
            "; {} changed since the search",
            plural(changed, "file")
        ));
    }
    if failed > 0 {
        summary.push_str(&format!("; {} could not be written", plural(failed, "file")));
    }
    summary
}

/// How a part of a line found is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    /// A match.
    Found,
    /// A match a replacement would take out.
    Removed,
    /// What would replace it.
    Inserted,
}

/// The text of a line found, with its parts marked: its matches or, while
/// replacing, each match struck out and followed by what would replace it.
fn marked_line(hit: &LineHit, replacing: Option<(&Matcher, &str)>) -> (String, Vec<(Range<usize>, Mark)>) {
    let Some((matcher, with)) = replacing else {
        let marks = hit
            .found
            .iter()
            .map(|range| (range.clone(), Mark::Found))
            .collect();
        return (hit.text.clone(), marks);
    };
    let mut text = String::with_capacity(hit.text.len() + 16);
    let mut marks = Vec::new();
    let mut at = 0;
    for range in &hit.found {
        if range.start < at || range.end > hit.text.len() {
            continue;
        }
        text.push_str(&hit.text[at..range.start]);
        let matched = &hit.text[range.clone()];
        let start = text.len();
        text.push_str(matched);
        marks.push((start..text.len(), Mark::Removed));
        // Shown on the one row.
        let replacement = matcher
            .replacement(matched, with)
            .replace("\r\n", "↵")
            .replace('\n', "↵");
        if !replacement.is_empty() {
            let start = text.len();
            text.push_str(&replacement);
            marks.push((start..text.len(), Mark::Inserted));
        }
        at = range.end;
    }
    text.push_str(&hit.text[at..]);
    (text, marks)
}

/// A file or folder being dragged out of the tree.
#[derive(Clone)]
pub struct DraggedPath {
    pub path: PathBuf,
    name: SharedString,
    is_dir: bool,
}

/// The chip that follows the pointer while a path is dragged.
struct PathPreview(DraggedPath);

impl Render for PathPreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(26.))
            .max_w(px(260.))
            .px(px(9.))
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
            .child(icon(
                if self.0.is_dir { "folder" } else { "file" },
                px(13.),
                theme::text_muted(),
            ))
            .child(div().min_w_0().truncate().child(self.0.name.clone()))
    }
}

#[derive(Clone)]
struct Child {
    name: SharedString,
    path: PathBuf,
    is_dir: bool,
    dimmed: bool,
}

struct Row {
    path: PathBuf,
    name: SharedString,
    depth: usize,
    is_dir: bool,
    expanded: bool,
    dimmed: bool,
}

pub struct FileTree {
    root: PathBuf,
    children: HashMap<PathBuf, Arc<Vec<Child>>>,
    mtimes: HashMap<PathBuf, SystemTime>,
    expanded: HashSet<PathBuf>,
    loading: HashSet<PathBuf>,
    rows: Vec<Row>,
    selected: Option<PathBuf>,
    scroll: UniformListScrollHandle,
    search: Entity<TextInput>,
    replace: Entity<TextInput>,
    include: Entity<TextInput>,
    exclude: Entity<TextInput>,
    /// How the search box's text is matched.
    options: FindOptions,
    /// The row for what to replace matches with is open.
    replacing: bool,
    /// The files to include and exclude are showing.
    show_filters: bool,
    /// What is wrong with the query or the files to include or exclude.
    problem: Option<SharedString>,
    /// Every file in the folder, as of `indexed_at`.
    index: Arc<Vec<Indexed>>,
    indexed_at: Option<Instant>,
    indexing: bool,
    /// What the search box's text found; empty while it is empty.
    hits: Vec<Hit>,
    /// The files found by name, in `index`.
    name_hits: Vec<usize>,
    /// The files the lines found are in: the index as it was searched.
    searched: Arc<Vec<Indexed>>,
    /// The lines the text was found on, by file, and how each file was
    /// when it was read.
    lines: Vec<LineHit>,
    stamps: HashMap<usize, Stamp>,
    /// There were more lines than are listed.
    capped: bool,
    /// The query the lines were found with, which replaces them.
    found_with: Option<Matcher>,
    /// Files whose lines are folded away, until the query changes.
    collapsed: HashSet<PathBuf>,
    /// Replace All was asked for and waits to be confirmed.
    confirming: bool,
    /// What replacing last did.
    replace_note: Option<SharedString>,
    _replace_task: Option<Task<()>>,
    highlighted: usize,
    searching_text: bool,
    stop_text_search: Arc<AtomicBool>,
    hit_scroll: UniformListScrollHandle,
    _text_search: Option<Task<()>>,
    _poll: Task<()>,
}

impl EventEmitter<FileTreeEvent> for FileTree {}

impl Focusable for FileTree {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }
}

/// Lists a directory: folders first, then case-insensitive by name.
fn read_children(dir: &Path) -> Vec<Child> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut children: Vec<Child> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".DS_Store" || name == ".git" {
                return None;
            }
            let kind = entry.file_type().ok()?;
            let path = entry.path();
            let is_dir = if kind.is_symlink() {
                fs::metadata(&path)
                    .map(|meta| meta.is_dir())
                    .unwrap_or(false)
            } else {
                kind.is_dir()
            };
            let dimmed = name.starts_with('.') || (is_dir && NOISY_DIRS.contains(&name.as_str()));
            Some(Child {
                name: name.into(),
                path,
                is_dir,
                dimmed,
            })
        })
        .collect();
    children.sort_by_cached_key(|child| (!child.is_dir, child.name.to_lowercase()));
    children
}

fn dir_mtime(dir: &Path) -> Option<SystemTime> {
    fs::metadata(dir).and_then(|meta| meta.modified()).ok()
}

impl FileTree {
    pub fn new(root: PathBuf, cx: &mut Context<Self>) -> Self {
        // Directory mtimes change when entries are added or removed, so a
        // cheap periodic stat keeps the tree fresh while agents edit files.
        let poll = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(POLL_INTERVAL).await;
            let Ok(watched) = this.read_with(cx, |this: &Self, _| this.watched_dirs()) else {
                break;
            };
            let changed = cx
                .background_spawn(async move {
                    watched
                        .into_iter()
                        .filter(|(dir, mtime)| dir_mtime(dir) != *mtime)
                        .map(|(dir, _)| dir)
                        .collect::<Vec<_>>()
                })
                .await;
            if changed.is_empty() {
                continue;
            }
            if this
                .update(cx, |this, cx| {
                    for dir in changed {
                        this.load_dir(dir, cx);
                    }
                })
                .is_err()
            {
                break;
            }
        });

        let search = cx.new(|cx| TextInput::new("Search files", cx));
        cx.subscribe(&search, |this, _, event: &TextInputEvent, cx| match event {
            TextInputEvent::Changed => this.search_changed(cx),
            TextInputEvent::Submit => this.open_hit(this.highlighted, cx),
            TextInputEvent::Cancel => {
                if this.search.read(cx).text().is_empty() {
                    cx.emit(FileTreeEvent::Dismissed);
                } else {
                    this.search.update(cx, |search, cx| search.clear(cx));
                }
            }
            TextInputEvent::MoveDown => this.move_highlight(true, cx),
            TextInputEvent::MoveUp => this.move_highlight(false, cx),
        })
        .detach();
        let replace = cx.new(|cx| TextInput::new("Replace", cx));
        cx.subscribe(&replace, |this, _, event: &TextInputEvent, cx| match event {
            TextInputEvent::Changed => {
                this.confirming = false;
                cx.notify();
            }
            // Enter asks to replace everything, and again does it.
            TextInputEvent::Submit => this.request_replace_all(cx),
            TextInputEvent::Cancel => {
                if this.confirming {
                    this.confirming = false;
                    cx.notify();
                } else {
                    cx.emit(FileTreeEvent::Dismissed);
                }
            }
            TextInputEvent::MoveDown => this.move_highlight(true, cx),
            TextInputEvent::MoveUp => this.move_highlight(false, cx),
        })
        .detach();
        let include = cx.new(|cx| TextInput::new("e.g. *.ts, src/**/include", cx));
        let exclude = cx.new(|cx| TextInput::new("e.g. *.ts, src/**/exclude", cx));
        for filter in [&include, &exclude] {
            cx.subscribe(filter, |this, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Changed => {
                    this.confirming = false;
                    this.run_search(cx);
                }
                TextInputEvent::Submit => this.open_hit(this.highlighted, cx),
                TextInputEvent::Cancel => cx.emit(FileTreeEvent::Dismissed),
                TextInputEvent::MoveDown => this.move_highlight(true, cx),
                TextInputEvent::MoveUp => this.move_highlight(false, cx),
            })
            .detach();
        }

        let mut this = Self {
            search,
            replace,
            include,
            exclude,
            options: FindOptions::default(),
            replacing: false,
            show_filters: false,
            problem: None,
            index: Arc::new(Vec::new()),
            indexed_at: None,
            indexing: false,
            hits: Vec::new(),
            name_hits: Vec::new(),
            searched: Arc::new(Vec::new()),
            lines: Vec::new(),
            stamps: HashMap::new(),
            capped: false,
            found_with: None,
            collapsed: HashSet::new(),
            confirming: false,
            replace_note: None,
            _replace_task: None,
            highlighted: 0,
            searching_text: false,
            stop_text_search: Arc::new(AtomicBool::new(false)),
            hit_scroll: UniformListScrollHandle::new(),
            _text_search: None,
            root: root.clone(),
            children: HashMap::new(),
            mtimes: HashMap::new(),
            expanded: HashSet::new(),
            loading: HashSet::new(),
            rows: Vec::new(),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            _poll: poll,
        };
        this.expanded.insert(root.clone());
        this.load_dir(root, cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let dirs: Vec<PathBuf> = self
            .watched_dirs()
            .into_iter()
            .map(|(dir, _)| dir)
            .collect();
        for dir in dirs {
            self.load_dir(dir, cx);
        }
    }

    fn watched_dirs(&self) -> Vec<(PathBuf, Option<SystemTime>)> {
        self.expanded
            .iter()
            .filter(|dir| self.children.contains_key(*dir))
            .map(|dir| (dir.clone(), self.mtimes.get(dir).copied()))
            .collect()
    }

    fn load_dir(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if !self.loading.insert(dir.clone()) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let read_dir = dir.clone();
            let (children, mtime) = cx
                .background_spawn(async move {
                    let mtime = dir_mtime(&read_dir);
                    (read_children(&read_dir), mtime)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.loading.remove(&dir);
                this.apply_children(dir, children, mtime);
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_children(&mut self, dir: PathBuf, children: Vec<Child>, mtime: Option<SystemTime>) {
        match mtime {
            Some(mtime) => {
                self.mtimes.insert(dir.clone(), mtime);
            }
            None => {
                self.mtimes.remove(&dir);
            }
        }
        self.children.insert(dir, Arc::new(children));
        self.rebuild_rows();
    }

    fn rebuild_rows(&mut self) {
        fn visit(tree: &FileTree, dir: &Path, depth: usize, rows: &mut Vec<Row>) {
            let Some(children) = tree.children.get(dir) else {
                return;
            };
            for child in children.iter() {
                let expanded = child.is_dir && tree.expanded.contains(&child.path);
                rows.push(Row {
                    path: child.path.clone(),
                    name: child.name.clone(),
                    depth,
                    is_dir: child.is_dir,
                    expanded,
                    dimmed: child.dimmed,
                });
                if expanded {
                    visit(tree, &child.path, depth + 1, rows);
                }
            }
        }
        let mut rows = Vec::with_capacity(self.rows.len());
        visit(self, &self.root, 0, &mut rows);
        self.rows = rows;
    }

    fn toggle_dir(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.expanded.remove(&path) {
            self.expanded.insert(path.clone());
            // Show cached children immediately, then refresh in the background.
            self.load_dir(path, cx);
        }
        self.rebuild_rows();
        cx.notify();
    }

    fn click_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        let path = row.path.clone();
        self.selected = Some(path.clone());
        if row.is_dir {
            self.toggle_dir(path, cx);
        } else {
            cx.emit(FileTreeEvent::OpenFile(path, None));
            cx.notify();
        }
    }

    // ---- search ---------------------------------------------------------------

    fn query(&self, cx: &App) -> String {
        self.search.read(cx).text().trim().to_string()
    }

    /// Puts the keyboard in the search box with its text selected, as
    /// `⌘⇧F` does; `seed` is what to look for, if anything was selected.
    pub fn focus_search(&mut self, seed: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(seed) = seed.filter(|seed| *seed != self.search.read(cx).text()) {
            self.search.update(cx, |search, cx| search.set_text(&seed, cx));
        }
        let handle = self.search.read(cx).focus_handle(cx);
        window.focus(&handle);
        self.search
            .update(cx, |search, cx| search.select_everything(cx));
    }

    /// Whether the keyboard is in one of the search's fields.
    fn search_focused(&self, window: &Window, cx: &App) -> bool {
        [&self.search, &self.replace, &self.include, &self.exclude]
            .iter()
            .any(|input| input.read(cx).focus_handle(cx).is_focused(window))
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
                if *this.index != files {
                    this.index = Arc::new(files);
                }
                this.run_search(cx);
            });
        })
        .detach();
    }

    fn search_changed(&mut self, cx: &mut Context<Self>) {
        self.highlighted = 0;
        self.hit_scroll.scroll_to_item(0, ScrollStrategy::Top);
        // A new search shows all it finds, as in VS Code.
        self.collapsed.clear();
        self.confirming = false;
        self.replace_note = None;
        // Agents add and remove files all the time.
        let stale = self
            .indexed_at
            .is_none_or(|at| at.elapsed() > INDEX_LIFETIME);
        if stale && !self.query(cx).is_empty() {
            self.reindex(cx);
        }
        self.run_search(cx);
    }

    fn toggle_option(&mut self, change: impl FnOnce(&mut FindOptions), cx: &mut Context<Self>) {
        change(&mut self.options);
        self.confirming = false;
        self.run_search(cx);
    }

    /// Forgets the lines found.
    fn clear_text_hits(&mut self) {
        self.lines.clear();
        self.stamps.clear();
        self.capped = false;
        self.found_with = None;
    }

    fn rebuild_hits(&mut self) {
        let (searched, collapsed) = (&self.searched, &self.collapsed);
        let folded = |file: usize| {
            searched
                .get(file)
                .is_some_and(|file| collapsed.contains(&file.path))
        };
        let hits = result_rows(&self.name_hits, &self.lines, folded, self.capped);
        self.hits = hits;
        self.settle_highlight();
    }

    /// Finds names at once, and text shortly after typing stops. The lines
    /// found before stay until the new ones are in.
    fn run_search(&mut self, cx: &mut Context<Self>) {
        self.stop_text_search.store(true, Ordering::Relaxed);
        self._text_search = None;
        self.searching_text = false;
        self.problem = None;

        let query = self.query(cx);
        let filter = PathFilter::new(self.include.read(cx).text(), self.exclude.read(cx).text());
        let filter = match filter {
            Ok(filter) => Arc::new(filter),
            Err(problem) => {
                self.problem = Some(problem.into());
                self.name_hits.clear();
                self.clear_text_hits();
                self.rebuild_hits();
                cx.notify();
                return;
            }
        };
        self.name_hits = file_search::name_matches_where(&self.index, &query, MAX_NAME_HITS, |file| {
            filter.allows(&file.relative)
        });
        // Spaces count, as in VS Code, as long as there is more to it.
        let text = self.search.read(cx).text().to_string();
        let matcher = if query.chars().count() < file_search::MIN_TEXT_QUERY {
            None
        } else {
            match Matcher::new(&text, self.options) {
                Ok(matcher) => matcher,
                Err(problem) => {
                    self.problem = Some(problem.into());
                    None
                }
            }
        };
        let Some(matcher) = matcher.filter(|_| !self.index.is_empty()) else {
            self.clear_text_hits();
            self.rebuild_hits();
            cx.notify();
            return;
        };
        self.rebuild_hits();
        cx.notify();

        let stop = Arc::new(AtomicBool::new(false));
        self.stop_text_search = stop.clone();
        self.searching_text = true;
        let files = self.index.clone();
        self._text_search = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TEXT_SEARCH_DELAY).await;
            let (found, files, matcher) = cx
                .background_spawn(async move {
                    let found = file_search::text_matches(&files, &matcher, &filter, &stop);
                    (found, files, matcher)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.searching_text = false;
                this.searched = files;
                this.lines = found.lines;
                this.stamps = found.stamps;
                this.capped = found.capped;
                this.found_with = Some(matcher);
                this.rebuild_hits();
                cx.notify();
            });
        }));
    }

    /// Keeps the highlight on a row that can be picked.
    fn settle_highlight(&mut self) {
        let last = self.hits.len().saturating_sub(1);
        self.highlighted = self.highlighted.min(last);
        if !self.hits.get(self.highlighted).is_some_and(Hit::opens) {
            self.highlighted = (self.highlighted..self.hits.len())
                .find(|&row| self.hits[row].opens())
                .or_else(|| (0..self.highlighted).rev().find(|&row| self.hits[row].opens()))
                .unwrap_or(self.highlighted);
        }
    }

    fn move_highlight(&mut self, down: bool, cx: &mut Context<Self>) {
        let next = if down {
            (self.highlighted + 1..self.hits.len()).find(|&row| self.hits[row].opens())
        } else {
            (0..self.highlighted)
                .rev()
                .find(|&row| self.hits[row].opens())
        };
        if let Some(next) = next {
            self.highlighted = next;
            self.hit_scroll
                .scroll_to_item(next, ScrollStrategy::Center);
            cx.notify();
        }
    }

    fn open_hit(&mut self, row: usize, cx: &mut Context<Self>) {
        let (path, line) = match self.hits.get(row) {
            Some(Hit::File(file)) => (self.index.get(*file).map(|file| file.path.clone()), None),
            Some(Hit::Line(index)) => {
                let Some(hit) = self.lines.get(*index) else {
                    return;
                };
                let path = self.searched.get(hit.file).map(|file| file.path.clone());
                (path, Some(hit.line))
            }
            _ => return,
        };
        if let Some(path) = path {
            self.highlighted = row;
            cx.emit(FileTreeEvent::OpenFile(path, line));
            cx.notify();
        }
    }

    /// Folds a file's lines away, or opens them out again.
    fn toggle_group(&mut self, file: usize, cx: &mut Context<Self>) {
        let Some(path) = self.searched.get(file).map(|file| file.path.clone()) else {
            return;
        };
        if !self.collapsed.remove(&path) {
            self.collapsed.insert(path);
        }
        self.rebuild_hits();
        cx.notify();
    }

    /// Whether every file's lines are folded away.
    fn all_collapsed(&self) -> bool {
        group_lines(&self.lines).iter().all(|group| {
            self.searched
                .get(group.file)
                .is_some_and(|file| self.collapsed.contains(&file.path))
        })
    }

    fn collapse_all(&mut self, collapse: bool, cx: &mut Context<Self>) {
        self.collapsed.clear();
        if collapse {
            let paths: Vec<PathBuf> = group_lines(&self.lines)
                .iter()
                .filter_map(|group| self.searched.get(group.file))
                .map(|file| file.path.clone())
                .collect();
            self.collapsed.extend(paths);
        }
        self.rebuild_hits();
        cx.notify();
    }

    // ---- replacing ------------------------------------------------------------

    fn toggle_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.replacing = !self.replacing;
        self.confirming = false;
        let input = if self.replacing {
            &self.replace
        } else {
            &self.search
        };
        let handle = input.read(cx).focus_handle(cx);
        window.focus(&handle);
        cx.notify();
    }

    /// The numbers of the lines found in a file, from its group.
    fn group_targets(&self, group: &Group) -> (usize, Vec<u32>) {
        let lines = self.lines[group.lines.clone()]
            .iter()
            .map(|hit| hit.line)
            .collect();
        (group.file, lines)
    }

    /// Replace All: the first time asks to be confirmed, the second does it.
    fn request_replace_all(&mut self, cx: &mut Context<Self>) {
        if !self.replacing || self.lines.is_empty() || self._replace_task.is_some() {
            return;
        }
        if !self.confirming {
            self.confirming = true;
            cx.notify();
            return;
        }
        self.confirming = false;
        let targets = group_lines(&self.lines)
            .iter()
            .map(|group| self.group_targets(group))
            .collect();
        self.replace_in(targets, cx);
    }

    fn replace_file(&mut self, file: usize, cx: &mut Context<Self>) {
        let groups = group_lines(&self.lines);
        if let Some(group) = groups.iter().find(|group| group.file == file) {
            let target = self.group_targets(group);
            self.replace_in(vec![target], cx);
        }
    }

    fn replace_line(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(hit) = self.lines.get(index) {
            let target = (hit.file, vec![hit.line]);
            self.replace_in(vec![target], cx);
        }
    }

    /// Replaces the matches on the given lines (by number) of the given
    /// files, off the UI thread, then searches again.
    fn replace_in(&mut self, targets: Vec<(usize, Vec<u32>)>, cx: &mut Context<Self>) {
        let Some(matcher) = self.found_with.clone() else {
            return;
        };
        if self._replace_task.is_some() {
            return;
        }
        let with = self.replace.read(cx).text().to_string();
        let jobs: Vec<(PathBuf, Vec<u32>, Option<Stamp>)> = targets
            .into_iter()
            .filter_map(|(file, lines)| {
                let path = self.searched.get(file)?.path.clone();
                Some((path, lines, self.stamps.get(&file).copied()))
            })
            .collect();
        self._replace_task = Some(cx.spawn(async move |this, cx| {
            let summary = cx
                .background_spawn(async move {
                    let (mut replaced, mut files, mut changed, mut failed) = (0, 0, 0, 0);
                    for (path, lines, stamp) in jobs {
                        match file_search::replace_in_file(&path, &matcher, &with, Some(&lines), stamp) {
                            Ok(0) => {}
                            Ok(count) => {
                                replaced += count;
                                files += 1;
                            }
                            Err(Unreplaced::Changed) => changed += 1,
                            Err(Unreplaced::Unreadable) => failed += 1,
                        }
                    }
                    replace_summary(replaced, files, changed, failed)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this._replace_task = None;
                this.replace_note = Some(summary.into());
                this.run_search(cx);
            });
        }));
        cx.notify();
    }

    // ---- drawing the search -----------------------------------------------------

    /// A small button that shows only while the pointer is over its row.
    fn row_button(
        id: impl Into<gpui::ElementId>,
        group: &'static str,
        glyph: &'static str,
        tip: &'static str,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .absolute()
            .right(px(6.))
            .size(px(18.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .bg(theme::bg_hover())
            .invisible()
            .group_hover(group, |style| style.visible())
            .hover(|style| style.bg(theme::bg_active()))
            .tooltip(move |_, cx| cx.new(|_| TextTip(tip.into())).into())
            .child(icon(glyph, px(12.), theme::text_muted()))
    }

    fn render_hit(&self, row: usize, search_focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let base = div()
            .id(("file-hit", row))
            .h(theme::row_height())
            .w_full()
            .relative()
            .flex()
            .items_center()
            .gap(px(5.))
            .pr_2();
        let menu = |path: Option<PathBuf>| {
            cx.listener(move |_, event: &MouseDownEvent, _, cx| {
                if let Some(path) = path.clone() {
                    cx.emit(FileTreeEvent::Menu {
                        position: event.position,
                        path,
                    });
                }
            })
        };
        let highlighted = search_focused && row == self.highlighted;
        match &self.hits[row] {
            Hit::Heading(label) => base
                .pl(px(10.))
                .text_size(px(10.5))
                .text_color(theme::text_faint())
                .child(label.clone())
                .into_any_element(),
            Hit::Text {
                results,
                files,
                capped,
            } => {
                let more = if *capped { "+" } else { "" };
                let summary = format!(
                    "TEXT  {results}{more} {} in {}",
                    if *results == 1 { "result" } else { "results" },
                    plural(*files, "file")
                );
                let collapse = !self.all_collapsed();
                base.pl(px(10.))
                    .text_size(px(10.5))
                    .text_color(theme::text_faint())
                    .child(div().flex_1().min_w_0().truncate().child(summary))
                    .child(
                        div()
                            .id("search-collapse-all")
                            .flex_none()
                            .px(px(4.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::bg_hover()).text_color(theme::text_muted()))
                            .child(if collapse { "Collapse All" } else { "Expand All" })
                            .on_click(cx.listener(move |this, _, _, cx| this.collapse_all(collapse, cx))),
                    )
                    .into_any_element()
            }
            Hit::File(file) => {
                let file = self.index.get(*file);
                let (name, folder) = file
                    .map(|file| (file.name().to_string(), file.folder().to_string()))
                    .unwrap_or_default();
                base.pl(px(10.))
                    .text_color(theme::text_muted())
                    .child(icon("file", px(14.), theme::text_faint()))
                    .child(div().flex_none().child(SharedString::from(name)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(theme::text_faint())
                            .child(SharedString::from(folder)),
                    )
                    .on_mouse_down(MouseButton::Right, menu(file.map(|file| file.path.clone())))
                    .cursor_pointer()
                    .when(highlighted, |row| row.bg(theme::bg_hover()))
                    .hover(|style| style.bg(theme::bg_hover()))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_hit(row, cx)))
                    .into_any_element()
            }
            Hit::Group {
                file,
                count,
                collapsed,
            } => {
                let file = *file;
                let found = self.searched.get(file);
                let (name, folder) = found
                    .map(|file| (file.name().to_string(), file.folder().to_string()))
                    .unwrap_or_default();
                base.pl(px(4.))
                    .group("search-group")
                    .text_color(theme::text())
                    .child(icon(
                        if *collapsed {
                            "chevron-right"
                        } else {
                            "chevron-down"
                        },
                        px(12.),
                        theme::text_faint(),
                    ))
                    .child(icon("file", px(14.), theme::text_faint()))
                    .child(div().flex_none().child(SharedString::from(name)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(theme::text_faint())
                            .child(SharedString::from(folder)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(5.))
                            .rounded(px(7.))
                            .bg(theme::bg_active())
                            .text_size(px(10.5))
                            .text_color(theme::text_muted())
                            .child(SharedString::from(count.to_string())),
                    )
                    .when(self.replacing, |group| {
                        group.child(
                            Self::row_button(("replace-file", row), "search-group", "check", "Replace in File")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.replace_file(file, cx);
                                })),
                        )
                    })
                    .on_mouse_down(MouseButton::Right, menu(found.map(|file| file.path.clone())))
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::bg_hover()))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(file, cx)))
                    .into_any_element()
            }
            Hit::Line(index) => {
                let index = *index;
                let Some(hit) = self.lines.get(index) else {
                    return base.into_any_element();
                };
                let with = self.replace.read(cx).text().to_string();
                let replacing = self
                    .found_with
                    .as_ref()
                    .filter(|_| self.replacing)
                    .map(|matcher| (matcher, with.as_str()));
                let (text, marks) = marked_line(hit, replacing);
                let tint = |color: Rgba| Rgba { a: 0.25, ..color }.into();
                let styles = marks.into_iter().map(|(range, mark)| {
                    let style = match mark {
                        Mark::Found => HighlightStyle {
                            background_color: Some(find::match_color()),
                            color: Some(theme::text().into()),
                            ..HighlightStyle::default()
                        },
                        Mark::Removed => HighlightStyle {
                            background_color: Some(tint(theme::red())),
                            strikethrough: Some(StrikethroughStyle {
                                thickness: px(1.),
                                color: None,
                            }),
                            ..HighlightStyle::default()
                        },
                        Mark::Inserted => HighlightStyle {
                            background_color: Some(tint(theme::green())),
                            color: Some(theme::text().into()),
                            ..HighlightStyle::default()
                        },
                    };
                    (range, style)
                });
                let path = self.searched.get(hit.file).map(|file| file.path.clone());
                base.pl(px(30.))
                    .group("search-line")
                    .text_color(theme::text_muted())
                    .child(
                        div()
                            .flex_none()
                            .min_w(px(22.))
                            .text_size(px(11.))
                            .text_color(theme::text_faint())
                            .child(SharedString::from(hit.line.to_string())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(theme::MONO_FONT)
                            .text_size(px(11.5))
                            .child(StyledText::new(SharedString::from(text)).with_highlights(styles)),
                    )
                    .when(self.replacing, |line| {
                        line.child(
                            Self::row_button(("replace-line", row), "search-line", "check", "Replace")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.replace_line(index, cx);
                                })),
                        )
                    })
                    .on_mouse_down(MouseButton::Right, menu(path))
                    .cursor_pointer()
                    .when(highlighted, |row| row.bg(theme::bg_hover()))
                    .hover(|style| style.bg(theme::bg_hover()))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_hit(row, cx)))
                    .into_any_element()
            }
        }
    }

    fn render_results(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.hits.is_empty() {
            let message = if self.problem.is_some() {
                ""
            } else if self.indexing || self.searching_text || self.indexed_at.is_none() {
                "Searching…"
            } else {
                "No files or text match"
            };
            return div()
                .p_3()
                .text_color(theme::text_faint())
                .child(message)
                .into_any_element();
        }
        uniform_list(
            "file-hits",
            self.hits.len(),
            cx.processor(|this, range: std::ops::Range<usize>, window, cx| {
                let search_focused = this.search_focused(window, cx);
                range
                    .map(|row| this.render_hit(row, search_focused, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.hit_scroll.clone())
        .size_full()
        .into_any_element()
    }

    /// The search box, and under it what to replace with and the files to
    /// include and exclude, as VS Code lays them out.
    fn render_search_box(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let options = self.options;
        let field = || {
            div()
                .flex_1()
                .min_w_0()
                .h(px(28.))
                .pl(px(8.))
                .pr(px(3.))
                .flex()
                .items_center()
                .gap(px(2.))
                .rounded(px(6.))
                .bg(theme::bg_input())
                .border_1()
                .border_color(theme::border())
        };
        let searching = !self.query(cx).is_empty();
        let filters_set = !self.include.read(cx).text().trim().is_empty()
            || !self.exclude.read(cx).text().trim().is_empty();

        let search_row = div()
            .flex()
            .items_center()
            .gap(px(2.))
            .child(
                div()
                    .id("search-toggle-replace")
                    .w(px(16.))
                    .h(px(28.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::bg_hover()))
                    .tooltip(|_, cx| cx.new(|_| TextTip("Toggle Replace".into())).into())
                    .child(icon(
                        if self.replacing {
                            "chevron-down"
                        } else {
                            "chevron-right"
                        },
                        px(12.),
                        theme::text_faint(),
                    ))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_replace(window, cx))),
            )
            .child(
                field()
                    .when(self.problem.is_some(), |field| field.border_color(theme::red()))
                    .child(self.search.clone())
                    .child(
                        find::toggle_button("search-case", "Aa", options.match_case, "Match Case (⌥⌘C)")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_option(|options| options.match_case ^= true, cx)
                            })),
                    )
                    .child(
                        find::toggle_button(
                            "search-word",
                            "ab",
                            options.whole_word,
                            "Match Whole Word (⌥⌘W)",
                        )
                        .underline()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_option(|options| options.whole_word ^= true, cx)
                        })),
                    )
                    .child(
                        find::toggle_button(
                            "search-regex",
                            ".*",
                            options.regex,
                            "Use Regular Expression (⌥⌘R)",
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_option(|options| options.regex ^= true, cx)
                        })),
                    ),
            );

        let replace_row = self.replacing.then(|| {
            div()
                .mt(px(4.))
                .flex()
                .items_center()
                .gap(px(2.))
                .child(div().w(px(16.)).flex_none())
                .child(
                    field().child(self.replace.clone()).child(
                        div()
                            .id("search-replace-all")
                            .h(px(20.))
                            .px(px(5.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .rounded(px(4.))
                            .text_size(px(11.))
                            .text_color(theme::text_muted())
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::bg_active()))
                            .tooltip(|_, cx| {
                                cx.new(|_| TextTip("Replace All (⌥⌘Enter)".into())).into()
                            })
                            .child("All")
                            .on_click(cx.listener(|this, _, _, cx| this.request_replace_all(cx))),
                    ),
                )
        });

        let confirm_row = (self.replacing && self.confirming).then(|| {
            let groups = group_lines(&self.lines);
            let count: usize = groups.iter().map(|group| group.count).sum();
            let with = self.replace.read(cx).text().to_string();
            let question = format!(
                "Replace {count} with “{with}” in {}?",
                plural(groups.len(), "file")
            );
            let button = |id: &'static str, label: &'static str, strong: bool| {
                div()
                    .id(id)
                    .flex_none()
                    .h(px(20.))
                    .px(px(7.))
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .when(strong, |button| {
                        button.bg(theme::accent()).text_color(theme::bg_app())
                    })
                    .when(!strong, |button| {
                        button
                            .text_color(theme::text_muted())
                            .hover(|style| style.bg(theme::bg_hover()))
                    })
                    .child(label)
            };
            div()
                .mt(px(4.))
                .ml(px(18.))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.))
                .text_size(px(11.5))
                .child(
                    div()
                        .w_full()
                        .text_color(theme::text())
                        .child(SharedString::from(question)),
                )
                .child(
                    button("search-confirm-replace", "Replace", true)
                        .on_click(cx.listener(|this, _, _, cx| this.request_replace_all(cx))),
                )
                .child(
                    button("search-cancel-replace", "Cancel", false).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.confirming = false;
                            cx.notify();
                        },
                    )),
                )
        });

        let note = self
            .problem
            .clone()
            .map(|problem| (problem, true))
            .or_else(|| self.replace_note.clone().map(|note| (note, false)));
        let details_row = (searching || self.show_filters || filters_set || note.is_some()).then(|| {
            div()
                .mt(px(2.))
                .h(px(18.))
                .pl(px(18.))
                .flex()
                .items_center()
                .gap(px(4.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.))
                        .when_some(note, |row, (note, problem)| {
                            row.text_color(if problem {
                                theme::red()
                            } else {
                                theme::text_faint()
                            })
                            .child(note)
                        }),
                )
                .child(
                    div()
                        .id("search-details")
                        .flex_none()
                        .h(px(16.))
                        .px(px(5.))
                        .flex()
                        .items_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_size(px(12.))
                        .text_color(if filters_set && !self.show_filters {
                            theme::accent()
                        } else {
                            theme::text_faint()
                        })
                        .hover(|style| style.bg(theme::bg_hover()))
                        .tooltip(|_, cx| cx.new(|_| TextTip("Toggle Search Details".into())).into())
                        .child("…")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.show_filters = !this.show_filters;
                            if this.show_filters {
                                let handle = this.include.read(cx).focus_handle(cx);
                                window.focus(&handle);
                            }
                            cx.notify();
                        })),
                )
        });

        let filter_rows = self.show_filters.then(|| {
            let label = |text: &'static str| {
                div()
                    .mt(px(3.))
                    .mb(px(2.))
                    .text_size(px(11.))
                    .text_color(theme::text_faint())
                    .child(text)
            };
            div()
                .pl(px(18.))
                .flex()
                .flex_col()
                .child(label("files to include"))
                .child(field().child(self.include.clone()))
                .child(label("files to exclude"))
                .child(field().child(self.exclude.clone()))
        });

        div()
            .key_context("FileSearch")
            .on_action(cx.listener(|this, _: &ToggleMatchCase, _, cx| {
                this.toggle_option(|options| options.match_case ^= true, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleWholeWord, _, cx| {
                this.toggle_option(|options| options.whole_word ^= true, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleRegex, _, cx| {
                this.toggle_option(|options| options.regex ^= true, cx)
            }))
            .on_action(cx.listener(|this, _: &ReplaceAll, _, cx| this.request_replace_all(cx)))
            .flex_none()
            .ml(px(4.))
            .mr(px(8.))
            .mt(px(2.))
            .mb(px(4.))
            .flex()
            .flex_col()
            .child(search_row)
            .children(replace_row)
            .children(confirm_row)
            .children(details_row)
            .children(filter_rows)
    }


    /// Highlights `path`, expanding its ancestors and scrolling it into view.
    pub fn reveal(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(path) {
            return;
        }
        self.selected = Some(path.to_path_buf());
        if let Ok(relative) = path.strip_prefix(&self.root) {
            // Ancestors are few, so load any missing ones synchronously.
            let mut dir = self.root.clone();
            let mut ancestors = vec![dir.clone()];
            let mut components = relative.components().peekable();
            while let Some(component) = components.next() {
                dir.push(component);
                if components.peek().is_some() || dir.is_dir() {
                    ancestors.push(dir.clone());
                }
            }
            for dir in ancestors {
                self.expanded.insert(dir.clone());
                if !self.children.contains_key(&dir) {
                    let mtime = dir_mtime(&dir);
                    self.apply_children(dir.clone(), read_children(&dir), mtime);
                }
            }
            self.rebuild_rows();
            if let Some(index) = self.rows.iter().position(|row| row.path == path) {
                self.scroll.scroll_to_item(index, ScrollStrategy::Center);
            }
        }
        cx.notify();
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let row = &self.rows[index];
        let selected = self.selected.as_deref() == Some(row.path.as_path());
        let text_color = if row.dimmed {
            theme::text_faint()
        } else if selected {
            theme::text()
        } else {
            theme::text_muted()
        };
        let chevron = if !row.is_dir {
            div().size(px(12.)).flex_none().into_any_element()
        } else if row.expanded {
            icon("chevron-down", px(12.), theme::text_faint()).into_any_element()
        } else {
            icon("chevron-right", px(12.), theme::text_faint()).into_any_element()
        };
        let glyph = if row.is_dir {
            icon(
                if row.expanded {
                    "folder-open"
                } else {
                    "folder"
                },
                px(14.),
                theme::accent(),
            )
        } else {
            icon("file", px(14.), theme::text_faint())
        };

        div()
            .id(index)
            .h(theme::row_height())
            .w_full()
            .flex()
            .items_center()
            .gap(px(5.))
            .pl(px(8. + row.depth as f32 * 12.))
            .pr_2()
            .text_color(text_color)
            .when(selected, |row| row.bg(theme::bg_active()))
            .hover(|style| style.bg(theme::bg_hover()))
            .cursor_pointer()
            .child(chevron)
            .child(glyph)
            .child(div().flex_1().min_w_0().truncate().child(row.name.clone()))
            .on_click(cx.listener(move |this, _, _, cx| this.click_row(index, cx)))
            .on_mouse_down(MouseButton::Right, {
                let path = row.path.clone();
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.selected = Some(path.clone());
                    cx.emit(FileTreeEvent::Menu {
                        position: event.position,
                        path: path.clone(),
                    });
                    cx.notify();
                })
            })
            // Drag onto a terminal to type the path there.
            .on_drag(
                DraggedPath {
                    path: row.path.clone(),
                    name: row.name.clone(),
                    is_dir: row.is_dir,
                },
                |dragged, _, _, cx| cx.new(|_| PathPreview(dragged.clone())),
            )
    }
}

impl Render for FileTree {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let searching = !self.search.read(cx).text().trim().is_empty();
        let body = if searching {
            self.render_results(cx)
        } else if self.rows.is_empty() {
            let message = if self.loading.is_empty() {
                "Empty folder"
            } else {
                "Loading…"
            };
            div()
                .p_3()
                .text_color(theme::text_faint())
                .child(message)
                .into_any_element()
        } else {
            uniform_list(
                "file-tree",
                self.rows.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                    range
                        .map(|index| this.render_row(index, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.scroll.clone())
            .size_full()
            .into_any_element()
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_search_box(cx))
            .child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(file: usize, line: u32, count: usize) -> LineHit {
        LineHit {
            file,
            line,
            text: String::new(),
            found: Vec::new(),
            count,
        }
    }

    /// One letter per row: `h`eading, `t`ext heading, `f`ile found by
    /// name, `g`roup of lines, `l`ine.
    fn shape(rows: &[Hit]) -> String {
        rows.iter()
            .map(|row| match row {
                Hit::Heading(_) => 'h',
                Hit::Text { .. } => 't',
                Hit::File(_) => 'f',
                Hit::Group { .. } => 'g',
                Hit::Line(_) => 'l',
            })
            .collect()
    }

    #[test]
    fn results_group_names_then_lines_by_file() {
        let lines = vec![line(1, 3, 2), line(1, 9, 1), line(5, 1, 4)];
        let rows = result_rows(&[4, 2], &lines, |_| false, false);
        assert_eq!(shape(&rows), "hfftgllgl");
        // Headings and files' groups are not things to open.
        assert_eq!(
            rows.iter().map(Hit::opens).collect::<Vec<_>>(),
            vec![false, true, true, false, false, true, true, false, true]
        );
        // What the heading over the lines adds up.
        assert_eq!(
            rows[3],
            Hit::Text {
                results: 7,
                files: 2,
                capped: false
            }
        );
        assert_eq!(
            rows[4],
            Hit::Group {
                file: 1,
                count: 3,
                collapsed: false
            }
        );
        assert_eq!(shape(&result_rows(&[], &[line(0, 1, 1)], |_| false, true)), "tgl");
        assert_eq!(shape(&result_rows(&[7], &[], |_| false, false)), "hf");
        assert!(result_rows(&[], &[], |_| false, false).is_empty());
    }

    #[test]
    fn a_collapsed_file_keeps_its_row_and_folds_its_lines() {
        let lines = vec![line(1, 3, 1), line(1, 9, 1), line(5, 1, 1)];
        let rows = result_rows(&[], &lines, |file| file == 1, false);
        assert_eq!(shape(&rows), "tggl");
        assert_eq!(
            rows[1],
            Hit::Group {
                file: 1,
                count: 2,
                collapsed: true
            }
        );
        // Lines are named by their place among all the lines found.
        assert_eq!(rows[3], Hit::Line(2));
        assert_eq!(
            group_lines(&lines),
            vec![
                Group {
                    file: 1,
                    lines: 0..2,
                    count: 2
                },
                Group {
                    file: 5,
                    lines: 2..3,
                    count: 1
                }
            ]
        );
    }

    #[test]
    fn a_line_shows_its_matches_or_what_replacing_them_makes() {
        let hit = LineHit {
            file: 0,
            line: 1,
            text: "let width = width + 1;".into(),
            found: vec![4..9, 12..17],
            count: 2,
        };
        let (text, marks) = marked_line(&hit, None);
        assert_eq!(text, hit.text);
        assert_eq!(marks, vec![(4..9, Mark::Found), (12..17, Mark::Found)]);

        let matcher = Matcher::new("width", FindOptions::default()).unwrap().unwrap();
        let (text, marks) = marked_line(&hit, Some((&matcher, "size")));
        assert_eq!(text, "let widthsize = widthsize + 1;");
        let parts: Vec<(&str, Mark)> = marks
            .iter()
            .map(|(range, mark)| (&text[range.clone()], *mark))
            .collect();
        assert_eq!(
            parts,
            vec![
                ("width", Mark::Removed),
                ("size", Mark::Inserted),
                ("width", Mark::Removed),
                ("size", Mark::Inserted)
            ]
        );
        // Replacing with nothing only strikes the match out.
        let (text, marks) = marked_line(&hit, Some((&matcher, "")));
        assert_eq!(text, hit.text);
        assert_eq!(marks.len(), 2);
    }

    #[test]
    fn replacing_says_what_it_did_and_what_it_left() {
        assert_eq!(replace_summary(3, 1, 0, 0), "Replaced 3 in 1 file");
        assert_eq!(
            replace_summary(12, 4, 1, 2),
            "Replaced 12 in 4 files; 1 file changed since the search; 2 files could not be written"
        );
        assert_eq!(
            replace_summary(0, 0, 2, 0),
            "Nothing was replaced; 2 files changed since the search"
        );
    }
}
