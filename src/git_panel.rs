//! The sidebar's Git section, as VS Code's Source Control: a box for the
//! commit message over the folder's changed files, staged and not, each
//! opened in the file viewer with its changes marked.

use std::collections::HashSet;
use std::path::PathBuf;

use gpui::{
    actions, div, prelude::*, uniform_list, AnyElement, App, Context, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, HighlightStyle, KeyBinding, MouseButton, MouseDownEvent,
    Pixels, Point, PromptLevel, Rgba, SharedString, StrikethroughStyle, StyledText, Task,
    UniformListScrollHandle, Window,
};

use crate::agent::style;
use crate::agent::view::TextTip;
use crate::assets::icon;
use crate::git::{self, Change, FileChange, Op, Status};
use crate::platform::keys;
use crate::scale::px;
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme;

actions!(git_panel, [Commit]);

/// `⌘Return` in the message box commits, as in VS Code; `Return` starts a
/// new line of the message.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new(
        keys("cmd-enter", "ctrl-enter"),
        Commit,
        Some("GitPanel"),
    )]);
}

pub enum GitPanelEvent {
    /// Show a changed file in the file viewer.
    OpenFile(PathBuf),
    /// A changed file was right-clicked.
    Menu {
        position: Point<Pixels>,
        path: PathBuf,
    },
    /// Escape in the message box: hand focus back to the panes.
    Dismissed,
}

/// The lists the changed files are sorted into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Group {
    Conflicts,
    Staged,
    Changes,
}

impl Group {
    fn title(self) -> &'static str {
        match self {
            Group::Conflicts => "Merge Changes",
            Group::Staged => "Staged Changes",
            Group::Changes => "Changes",
        }
    }

    fn files(self, status: &Status) -> &[FileChange] {
        match self {
            Group::Conflicts => &status.conflicts,
            Group::Staged => &status.staged,
            Group::Changes => &status.unstaged,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    /// A list's heading, which folds it.
    Heading(Group),
    /// A file, by its place in its list.
    File(Group, usize),
    /// How many more files changed than are listed.
    More,
}

/// What the section knows of the folder's repository.
enum State {
    /// Not read yet.
    Unknown,
    /// No repository here, or git could not be run: why.
    Missing(SharedString),
    Ready(Status),
}

pub struct GitPanel {
    /// The folder the window works in.
    root: PathBuf,
    /// The top folder of its repository, once found.
    repo: Option<PathBuf>,
    state: State,
    /// Where a branch with no upstream would be published.
    publish_to: Option<String>,
    message: Entity<TextInput>,
    rows: Vec<Row>,
    folded: HashSet<Group>,
    /// The file last picked, by its list and path.
    selected: Option<(Group, String)>,
    reading: bool,
    /// Read once more when the read under way is done.
    read_again: bool,
    /// What is being done to the repository, while it is.
    running: Option<&'static str>,
    /// What went wrong the last time something was done.
    error: Option<SharedString>,
    scroll: UniformListScrollHandle,
    _op: Option<Task<()>>,
}

impl EventEmitter<GitPanelEvent> for GitPanel {}

impl Focusable for GitPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.message.focus_handle(cx)
    }
}

/// The color VS Code marks a change with.
fn change_color(change: Change) -> Rgba {
    match change {
        Change::Modified | Change::TypeChanged => theme::yellow(),
        Change::Added | Change::Untracked | Change::Renamed | Change::Copied => theme::green(),
        Change::Deleted | Change::Conflicted => theme::red(),
    }
}

/// A file's name, and the folder it is in from the repository's top.
fn split_path(path: &str) -> (&str, &str) {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rsplit_once('/') {
        Some((folder, name)) => (name, folder),
        None => (trimmed, ""),
    }
}

fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

impl GitPanel {
    pub fn new(root: PathBuf, cx: &mut Context<Self>) -> Self {
        let message = cx.new(|cx| TextInput::multiline(Self::placeholder(None), cx));
        cx.subscribe(
            &message,
            |_, message, event: &TextInputEvent, cx| match event {
                TextInputEvent::Changed => cx.notify(),
                // Return breaks the line, as in VS Code; ⌘Return commits.
                TextInputEvent::Submit => {
                    message.update(cx, |message, cx| message.insert("\n", cx))
                }
                TextInputEvent::Cancel => cx.emit(GitPanelEvent::Dismissed),
                TextInputEvent::MoveDown | TextInputEvent::MoveUp => {}
            },
        )
        .detach();
        let mut this = Self {
            root,
            repo: None,
            state: State::Unknown,
            publish_to: None,
            message,
            rows: Vec::new(),
            folded: HashSet::new(),
            selected: None,
            reading: false,
            read_again: false,
            running: None,
            error: None,
            scroll: UniformListScrollHandle::new(),
            _op: None,
        };
        this.refresh(cx);
        this
    }

    fn placeholder(branch: Option<&str>) -> String {
        let key = if cfg!(target_os = "macos") {
            "⌘⏎"
        } else {
            "Ctrl+Enter"
        };
        match branch {
            Some(branch) => format!("Message ({key} to commit on \"{branch}\")"),
            None => format!("Message ({key} to commit)"),
        }
    }

    fn status(&self) -> Option<&Status> {
        match &self.state {
            State::Ready(status) => Some(status),
            _ => None,
        }
    }

    /// What the section's header says beside its name: the branch, how
    /// many files changed, and the commits not yet pushed or pulled.
    pub fn summary(&self) -> SharedString {
        let Some(status) = self.status() else {
            return SharedString::default();
        };
        let mut parts = Vec::new();
        match (&status.branch, &status.commit) {
            (Some(branch), _) => parts.push(branch.clone()),
            (None, Some(commit)) => parts.push(format!("detached at {commit}")),
            (None, None) => {}
        }
        let changed =
            status.staged.len() + status.unstaged.len() + status.conflicts.len() + status.more;
        if changed > 0 {
            parts.push(format!("{changed} changed"));
        }
        let mut sync = Vec::new();
        if status.behind > 0 {
            sync.push(format!("{}↓", status.behind));
        }
        if status.ahead > 0 {
            sync.push(format!("{}↑", status.ahead));
        }
        if !sync.is_empty() {
            parts.push(sync.join(" "));
        }
        parts.join(" · ").into()
    }

    /// Whether there is an upstream branch to pull from and push to.
    pub fn can_sync(&self) -> bool {
        self.status()
            .is_some_and(|status| status.upstream.is_some())
    }

    /// Reads the repository again, off the UI thread.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.reading {
            self.read_again = true;
            return;
        }
        // What is being done will read it when it is done.
        if self.running.is_some() {
            return;
        }
        self.reading = true;
        let root = self.root.clone();
        let repo = self.repo.clone();
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    let repo = match repo {
                        Some(repo) => repo,
                        None => git::repository(&root)?,
                    };
                    let status = git::status(&repo)?;
                    // A branch with nowhere to push to yet can be published,
                    // when there is a remote to publish it to.
                    let publish_to = (status.upstream.is_none()
                        && status.branch.is_some()
                        && !status.is_unborn())
                    .then(|| git::publish_remote(&repo))
                    .flatten();
                    Ok::<_, String>((repo, status, publish_to))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.reading = false;
                match read {
                    Ok((repo, status, publish_to)) => {
                        this.repo = Some(repo);
                        this.publish_to = publish_to;
                        this.set_status(status, cx);
                    }
                    Err(problem) => {
                        this.repo = None;
                        let problem = if problem.contains("not a git repository") {
                            "This folder is not in a git repository.".to_string()
                        } else {
                            problem
                        };
                        let changed =
                            !matches!(&this.state, State::Missing(old) if old.as_ref() == problem);
                        if changed {
                            this.state = State::Missing(problem.into());
                            this.rows.clear();
                            cx.notify();
                        }
                    }
                }
                if std::mem::take(&mut this.read_again) {
                    this.refresh(cx);
                }
            });
        })
        .detach();
    }

    fn set_status(&mut self, status: Status, cx: &mut Context<Self>) {
        if matches!(&self.state, State::Ready(old) if *old == status) {
            return;
        }
        let branch_changed = self.status().map(|old| &old.branch) != Some(&status.branch);
        if branch_changed {
            let placeholder = Self::placeholder(status.branch.as_deref());
            self.message
                .update(cx, |message, cx| message.set_placeholder(placeholder, cx));
        }
        self.state = State::Ready(status);
        self.rebuild_rows();
        cx.notify();
    }

    fn rebuild_rows(&mut self) {
        let mut rows = Vec::new();
        if let Some(status) = self.status() {
            for group in [Group::Conflicts, Group::Staged, Group::Changes] {
                let files = group.files(status);
                if files.is_empty() {
                    continue;
                }
                rows.push(Row::Heading(group));
                if !self.folded.contains(&group) {
                    rows.extend((0..files.len()).map(|index| Row::File(group, index)));
                }
            }
            if status.more > 0 {
                rows.push(Row::More);
            }
        }
        self.rows = rows;
    }

    fn toggle_group(&mut self, group: Group, cx: &mut Context<Self>) {
        if !self.folded.remove(&group) {
            self.folded.insert(group);
        }
        self.rebuild_rows();
        cx.notify();
    }

    fn file(&self, group: Group, index: usize) -> Option<&FileChange> {
        group.files(self.status()?).get(index)
    }

    /// Where a changed file is on disk.
    fn full_path(&self, file: &FileChange) -> Option<PathBuf> {
        let repo = self.repo.as_ref()?;
        Some(repo.join(file.path.trim_end_matches('/')))
    }

    fn click_file(&mut self, group: Group, index: usize, cx: &mut Context<Self>) {
        let Some(file) = self.file(group, index).cloned() else {
            return;
        };
        self.selected = Some((group, file.path.clone()));
        cx.notify();
        // A deleted file has nothing left to show, nor a folder git lists
        // whole.
        if file.change == Change::Deleted || file.is_folder() {
            return;
        }
        if let Some(path) = self.full_path(&file) {
            cx.emit(GitPanelEvent::OpenFile(path));
        }
    }

    // ---- doing things -----------------------------------------------------------

    /// Does `op`, then reads the repository again.
    fn perform(&mut self, op: Op, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let (Some(repo), Some(status)) = (self.repo.clone(), self.status().cloned()) else {
            return;
        };
        self.running = Some(op.doing());
        self.error = None;
        cx.notify();
        self._op = Some(cx.spawn(async move |this, cx| {
            let done = op.clone();
            let result = cx
                .background_spawn(async move { git::perform(&repo, &done, &status) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.running = None;
                match result {
                    Ok(()) => {
                        // The message went into the commit, unless it was
                        // changed while it did.
                        if let Op::Commit { message, .. } = &op {
                            if this.message.read(cx).text().trim() == message.trim() {
                                this.message.update(cx, |box_, cx| box_.clear(cx));
                            }
                        }
                    }
                    Err(error) => this.error = Some(error.into()),
                }
                this.refresh(cx);
                cx.notify();
            });
        }));
    }

    /// Asks before doing `op`, which cannot be taken back.
    fn confirm(
        &mut self,
        message: String,
        detail: Option<String>,
        button: &'static str,
        op: Op,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &message,
            detail.as_deref(),
            &[button, "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |this, cx| this.perform(op, cx));
            }
        })
        .detach();
    }

    fn stage(&mut self, files: Vec<FileChange>, cx: &mut Context<Self>) {
        let paths = files.into_iter().map(|file| file.path).collect();
        self.perform(Op::Stage(paths), cx);
    }

    /// Stages everything under Changes. Files in conflict are not among
    /// them: staging one marks it resolved, so that is done one at a time.
    fn stage_all(&mut self, cx: &mut Context<Self>) {
        let Some(status) = self.status() else {
            return;
        };
        let op = if status.conflicts.is_empty() {
            Op::StageAll
        } else {
            Op::Stage(
                status
                    .unstaged
                    .iter()
                    .map(|file| file.path.clone())
                    .collect(),
            )
        };
        self.perform(op, cx);
    }

    fn unstage(&mut self, files: Vec<FileChange>, cx: &mut Context<Self>) {
        // A rename comes back out of the index whole: its new path and the
        // old.
        let mut paths = Vec::new();
        for file in files {
            paths.push(file.path);
            paths.extend(file.from);
        }
        self.perform(Op::Unstage(paths), cx);
    }

    /// Discards the changes in `files` from the Changes list, after asking:
    /// tracked files go back to how they are staged or committed, and new
    /// files are deleted.
    fn discard(&mut self, files: Vec<FileChange>, window: &mut Window, cx: &mut Context<Self>) {
        let (untracked, tracked): (Vec<FileChange>, Vec<FileChange>) = files
            .into_iter()
            .filter(|file| !file.is_folder())
            .partition(|file| file.change == Change::Untracked);
        match (tracked.len(), untracked.len()) {
            (0, 0) => {}
            (0, 1) => {
                let name = split_path(&untracked[0].path).0.to_string();
                self.confirm(
                    format!("Delete \"{name}\"?"),
                    Some("It is new and not yet in git, so it cannot be brought back.".into()),
                    "Delete File",
                    Op::Delete(vec![untracked[0].path.clone()]),
                    window,
                    cx,
                );
            }
            (1, 0) => {
                let name = split_path(&tracked[0].path).0.to_string();
                self.confirm(
                    format!("Discard the changes in \"{name}\"?"),
                    Some("They will be lost for good.".into()),
                    "Discard Changes",
                    Op::Discard(vec![tracked[0].path.clone()]),
                    window,
                    cx,
                );
            }
            // All of the list: only the tracked files, as VS Code offers.
            // New files are left for deleting one at a time.
            (count, new) => {
                if count == 0 {
                    return;
                }
                let detail = if new > 0 {
                    format!(
                        "They will be lost for good. {} not yet in git will be kept.",
                        plural(new, "new file", "new files")
                    )
                } else {
                    "They will be lost for good.".into()
                };
                self.confirm(
                    format!("Discard the changes in {}?", plural(count, "file", "files")),
                    Some(detail),
                    "Discard Changes",
                    Op::Discard(tracked.into_iter().map(|file| file.path).collect()),
                    window,
                    cx,
                );
            }
        }
    }

    /// Commits the staged changes with the message typed, or, with nothing
    /// staged, everything, once asked, as VS Code's smart commit does.
    fn commit(&mut self, _: &Commit, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.message.read(cx).text().to_string();
        if message.trim().is_empty() || self.running.is_some() {
            return;
        }
        let Some(status) = self.status() else {
            return;
        };
        // Committing everything would take the conflict markers in too.
        if !status.conflicts.is_empty() {
            self.error = Some(
                "Resolve the conflicts under Merge Changes first: fix each file, then \
                 mark it resolved with +."
                    .into(),
            );
            cx.notify();
            return;
        }
        if !status.staged.is_empty() {
            self.perform(
                Op::Commit {
                    message,
                    all: false,
                },
                cx,
            );
            return;
        }
        if status.unstaged.is_empty() && status.conflicts.is_empty() && status.more == 0 {
            return;
        }
        let answer = window.prompt(
            PromptLevel::Info,
            "There are no staged changes to commit.",
            Some("Stage all the changes, new files included, and commit them?"),
            &["Commit All", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |this, cx| {
                    this.perform(Op::Commit { message, all: true }, cx)
                });
            }
        })
        .detach();
    }

    /// Pulls what is new upstream, then pushes what is new here.
    pub fn sync(&mut self, cx: &mut Context<Self>) {
        if self.can_sync() {
            self.perform(Op::Sync, cx);
        }
    }

    fn publish(&mut self, cx: &mut Context<Self>) {
        let (Some(remote), Some(branch)) = (
            self.publish_to.clone(),
            self.status().and_then(|status| status.branch.clone()),
        ) else {
            return;
        };
        self.perform(Op::Publish { remote, branch }, cx);
    }

    /// Puts the keyboard in the message box.
    pub fn focus_message(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.message.focus_handle(cx));
    }

    // ---- drawing ------------------------------------------------------------------

    /// A small button that shows while the pointer is over its row.
    fn row_button(
        id: impl Into<gpui::ElementId>,
        group: &'static str,
        glyph: &'static str,
        tip: &'static str,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .flex_none()
            .size(px(20.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .cursor_pointer()
            .invisible()
            .group_hover(group, |style| style.visible())
            .hover(|style| style.bg(theme::bg_active()))
            .tooltip(move |_, cx| cx.new(|_| TextTip(tip.into())).into())
            .child(icon(glyph, px(13.), theme::text_muted()))
    }

    /// The wide button under the message: commit, or once everything is
    /// committed, sync or publish the branch.
    fn render_main_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let status = self.status();
        let has_changes = status.is_some_and(|status| !status.is_clean());
        let typed = !self.message.read(cx).text().trim().is_empty();
        enum Main {
            Commit,
            Sync,
            Publish,
        }
        let (main, glyph, label): (Main, &'static str, SharedString) = match status {
            Some(status)
                if !has_changes
                    && status.upstream.is_some()
                    && status.ahead + status.behind > 0 =>
            {
                let mut label = String::from("Sync Changes");
                if status.behind > 0 {
                    label.push_str(&format!(" {}↓", status.behind));
                }
                if status.ahead > 0 {
                    label.push_str(&format!(" {}↑", status.ahead));
                }
                (Main::Sync, "sync", label.into())
            }
            Some(status)
                if !has_changes && status.upstream.is_none() && self.publish_to.is_some() =>
            {
                (Main::Publish, "upload", "Publish Branch".into())
            }
            _ => (Main::Commit, "check", "Commit".into()),
        };
        let (label, enabled): (SharedString, bool) = match self.running {
            Some(doing) => (doing.into(), false),
            None => {
                let enabled = match main {
                    Main::Commit => has_changes && typed,
                    Main::Sync | Main::Publish => true,
                };
                (label, enabled)
            }
        };
        let tip: &'static str = match main {
            Main::Commit => {
                if cfg!(target_os = "macos") {
                    "Commit (⌘⏎)"
                } else {
                    "Commit (Ctrl+Enter)"
                }
            }
            Main::Sync => "Pull what is new, then push what is new here",
            Main::Publish => "Push this branch and track it",
        };
        div()
            .id("git-main-button")
            .mx(px(8.))
            .mt(px(6.))
            .h(px(26.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .rounded(px(6.))
            .text_size(px(12.))
            .font_weight(FontWeight::MEDIUM)
            .when(enabled, |button| {
                button
                    .bg(theme::accent())
                    .text_color(style::on_accent())
                    .cursor_pointer()
                    .hover(|hovered| {
                        hovered.bg(style::mix(theme::accent(), gpui::white().into(), 0.1))
                    })
            })
            .when(!enabled, |button| {
                button
                    .bg(theme::bg_active())
                    .text_color(theme::text_faint())
            })
            .tooltip(move |_, cx| cx.new(|_| TextTip(tip.into())).into())
            .child(icon(
                glyph,
                px(13.),
                if enabled {
                    style::on_accent()
                } else {
                    theme::text_faint()
                },
            ))
            .child(label)
            .when(enabled, |button| {
                button.on_click(cx.listener(move |this, _, window, cx| match main {
                    Main::Commit => this.commit(&Commit, window, cx),
                    Main::Sync => this.sync(cx),
                    Main::Publish => this.publish(cx),
                }))
            })
    }

    fn render_error(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let error = self.error.clone()?;
        Some(
            div()
                .mx(px(8.))
                .mt(px(6.))
                .flex_none()
                .flex()
                .items_start()
                .gap(px(6.))
                .pl(px(8.))
                .pr(px(3.))
                .py(px(5.))
                .rounded(px(6.))
                .border_1()
                .border_color(style::mix(theme::red(), theme::bg_sidebar(), 0.5))
                .bg(style::mix(theme::red(), theme::bg_sidebar(), 0.88))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5))
                        .text_color(theme::text())
                        .child(error),
                )
                .child(
                    div()
                        .id("git-error-close")
                        .flex_none()
                        .size(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::bg_hover()))
                        .child(icon("close", px(10.), theme::text_muted()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.error = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_heading(&self, row: usize, group: Group, cx: &mut Context<Self>) -> AnyElement {
        let status = self.status();
        let files: Vec<FileChange> = status
            .map(|status| group.files(status).to_vec())
            .unwrap_or_default();
        let count = files.len();
        let folded = self.folded.contains(&group);
        let busy = self.running.is_some();
        let mut actions: Vec<AnyElement> = Vec::new();
        match group {
            Group::Staged => actions.push(
                Self::row_button(
                    ("git-unstage-all", row),
                    "git-heading",
                    "minus",
                    "Unstage All Changes",
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.perform(Op::UnstageAll, cx);
                }))
                .into_any_element(),
            ),
            Group::Changes => {
                let tracked = files.iter().any(|file| file.change != Change::Untracked);
                if tracked {
                    let discarded = files.clone();
                    actions.push(
                        Self::row_button(
                            ("git-discard-all", row),
                            "git-heading",
                            "discard",
                            "Discard All Changes",
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.discard(discarded.clone(), window, cx);
                        }))
                        .into_any_element(),
                    );
                }
                actions.push(
                    Self::row_button(
                        ("git-stage-all", row),
                        "git-heading",
                        "plus",
                        "Stage All Changes",
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.stage_all(cx);
                    }))
                    .into_any_element(),
                );
            }
            Group::Conflicts => {}
        }
        div()
            .id(("git-heading", row))
            .group("git-heading")
            .h(theme::row_height())
            .w_full()
            .flex()
            .items_center()
            .gap(px(4.))
            .pl(px(6.))
            .pr(px(8.))
            .cursor_pointer()
            .hover(|style| style.bg(theme::bg_hover()))
            .child(icon(
                if folded {
                    "chevron-right"
                } else {
                    "chevron-down"
                },
                px(12.),
                theme::text_faint(),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_muted())
                    .child(group.title()),
            )
            .when(!busy, |heading| heading.children(actions))
            .child(
                div()
                    .flex_none()
                    .min_w(px(18.))
                    .h(px(16.))
                    .px(px(5.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(theme::bg_active())
                    .text_size(px(10.5))
                    .text_color(theme::text_muted())
                    .child(count.to_string()),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(group, cx)))
            .into_any_element()
    }

    fn render_file(
        &self,
        row: usize,
        group: Group,
        index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(file) = self.file(group, index).cloned() else {
            return div()
                .id(("git-file", row))
                .h(theme::row_height())
                .into_any_element();
        };
        let selected = self
            .selected
            .as_ref()
            .is_some_and(|(picked, path)| *picked == group && *path == file.path);
        let (name, folder) = split_path(&file.path);
        let folder = match &file.from {
            // A rename says where it came from.
            Some(from) => format!("← {from}"),
            None => folder.to_string(),
        };
        let deleted = file.change == Change::Deleted;
        let name: SharedString = name.to_string().into();
        // A deleted file is struck through, as in VS Code.
        let name_text = if deleted {
            StyledText::new(name.clone())
                .with_highlights([(
                    0..name.len(),
                    HighlightStyle {
                        strikethrough: Some(StrikethroughStyle {
                            thickness: px(1.),
                            color: None,
                        }),
                        ..HighlightStyle::default()
                    },
                )])
                .into_any_element()
        } else {
            name.clone().into_any_element()
        };
        let color = change_color(file.change);
        let busy = self.running.is_some();

        let mut actions: Vec<AnyElement> = Vec::new();
        match group {
            Group::Changes => {
                if !file.is_folder() {
                    let discarded = file.clone();
                    actions.push(
                        Self::row_button(
                            ("git-discard", row),
                            "git-file",
                            "discard",
                            if file.change == Change::Untracked {
                                "Delete File"
                            } else {
                                "Discard Changes"
                            },
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.discard(vec![discarded.clone()], window, cx);
                        }))
                        .into_any_element(),
                    );
                }
                let staged = file.clone();
                actions.push(
                    Self::row_button(("git-stage", row), "git-file", "plus", "Stage Changes")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.stage(vec![staged.clone()], cx);
                        }))
                        .into_any_element(),
                );
            }
            Group::Staged => {
                let unstaged = file.clone();
                actions.push(
                    Self::row_button(("git-unstage", row), "git-file", "minus", "Unstage Changes")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.unstage(vec![unstaged.clone()], cx);
                        }))
                        .into_any_element(),
                );
            }
            Group::Conflicts => {
                let resolved = file.clone();
                actions.push(
                    Self::row_button(("git-resolve", row), "git-file", "plus", "Mark as Resolved")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.stage(vec![resolved.clone()], cx);
                        }))
                        .into_any_element(),
                );
            }
        }

        let describe = file.change.describe();
        let full_path = self.full_path(&file);
        div()
            .id(("git-file", row))
            .group("git-file")
            .relative()
            .h(theme::row_height())
            .w_full()
            .flex()
            .items_center()
            .gap(px(6.))
            .pl(px(22.))
            .pr(px(8.))
            .cursor_pointer()
            .when(selected, |row| row.bg(theme::bg_active()))
            .hover(|style| style.bg(theme::bg_hover()))
            .child(icon(
                if file.is_folder() { "folder" } else { "file" },
                px(14.),
                theme::text_faint(),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_baseline()
                    .gap(px(6.))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_none()
                            .max_w_full()
                            .truncate()
                            .text_color(if deleted {
                                theme::text_faint()
                            } else if selected {
                                theme::text()
                            } else {
                                theme::text_muted()
                            })
                            .child(name_text),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(theme::text_faint())
                            .child(folder),
                    ),
            )
            .when(!busy, |row| row.children(actions))
            .child(
                div()
                    .id(("git-letter", row))
                    .flex_none()
                    .w(px(12.))
                    .flex()
                    .justify_center()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .tooltip(move |_, cx| cx.new(|_| TextTip(describe.into())).into())
                    .child(file.change.letter()),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.click_file(group, index, cx)))
            .when_some(full_path, |row, path| {
                row.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        this.selected = Some((group, file.path.clone()));
                        cx.emit(GitPanelEvent::Menu {
                            position: event.position,
                            path: path.clone(),
                        });
                        cx.notify();
                    }),
                )
            })
            .into_any_element()
    }

    fn render_row(&self, row: usize, cx: &mut Context<Self>) -> AnyElement {
        match self.rows[row] {
            Row::Heading(group) => self.render_heading(row, group, cx),
            Row::File(group, index) => self.render_file(row, group, index, cx),
            Row::More => {
                let more = self.status().map_or(0, |status| status.more);
                div()
                    .id(("git-more", row))
                    .h(theme::row_height())
                    .w_full()
                    .flex()
                    .items_center()
                    .pl(px(22.))
                    .text_size(px(11.5))
                    .text_color(theme::text_faint())
                    .child(format!(
                        "and {} more not listed",
                        plural(more, "file", "files")
                    ))
                    .into_any_element()
            }
        }
    }
}

impl Render for GitPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let note = |text: SharedString| {
            div()
                .p_3()
                .text_color(theme::text_faint())
                .child(text)
                .into_any_element()
        };
        let list = match &self.state {
            State::Unknown => note("Reading…".into()),
            State::Missing(problem) => note(problem.clone()),
            State::Ready(_) if self.rows.is_empty() => note("No changes".into()),
            State::Ready(_) => uniform_list(
                "git-changes",
                self.rows.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                    range
                        .map(|row| this.render_row(row, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.scroll.clone())
            .size_full()
            .into_any_element(),
        };
        let ready = matches!(self.state, State::Ready(_));

        div()
            .key_context("GitPanel")
            .on_action(cx.listener(Self::commit))
            .size_full()
            .flex()
            .flex_col()
            .when(ready, |panel| {
                panel
                    .child(
                        // One row of text tall, and taller as the message
                        // wraps or breaks onto more lines.
                        div()
                            .flex_none()
                            .mx(px(8.))
                            .mt(px(2.))
                            .min_h(px(28.))
                            .py(px(3.))
                            .px(px(8.))
                            .rounded(px(6.))
                            .bg(theme::bg_input())
                            .border_1()
                            .border_color(theme::border())
                            .child(self.message.clone()),
                    )
                    .child(self.render_main_button(cx))
            })
            .children(self.render_error(cx))
            .child(div().flex_1().min_h_0().pt(px(4.)).child(list))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_splits_into_its_name_and_folder() {
        assert_eq!(split_path("src/agent/view.rs"), ("view.rs", "src/agent"));
        assert_eq!(split_path("README.md"), ("README.md", ""));
        assert_eq!(split_path("vendor/inner/"), ("inner", "vendor"));
    }
}
