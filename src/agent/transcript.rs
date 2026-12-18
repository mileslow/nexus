//! What an agent chat shows: the conversation as a list of entries, built
//! from the updates that either agent's protocol is read into.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

pub use super::review::FileEdits;

/// The most of a tool's output kept for showing.
const MAX_OUTPUT: usize = 24 * 1024;
/// The most lines of a change kept for showing.
const MAX_DIFF_LINES: usize = 1500;

/// One thing an agent's protocol said, in terms common to both agents.
#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    /// Which chat this is and what runs it, once the agent says.
    Session {
        id: String,
        model: Option<String>,
    },
    /// A better name for the chat than its first message.
    Title(String),
    /// Something the person said, read back from the chat's history.
    User(String),
    /// More of a reply being written.
    TextDelta { id: String, text: String },
    /// The whole of a reply.
    Text { id: String, text: String },
    ThinkingDelta { id: String, text: String },
    /// Thinking that has ended. Empty text keeps what streamed in.
    Thinking { id: String, text: String },
    /// A reply or a stretch of thinking stopped growing.
    Finish(String),
    /// A tool call began, or more became known about it.
    Tool(Tool),
    /// More of what a running tool printed.
    ToolOutput { id: String, text: String },
    /// The agent could not do what was asked yet, and should be asked
    /// again in a moment.
    RetryLater,
    /// The text of the file a tool call changed, as it was before the call.
    Original { id: String, text: String },
    /// A tool call ended.
    ToolDone {
        id: String,
        ok: bool,
        output: Option<String>,
        diff: Option<FileDiff>,
        detail: Option<String>,
    },
    /// A sub-agent working for this tool call took a step.
    SubagentStep { parent: String },
    /// The agent's to-do list, as it now stands.
    Todos { id: String, todos: Vec<Todo> },
    /// The agent wants an answer before it goes on.
    Ask(Ask),
    /// A question was answered, or no longer needs to be.
    Answered { request: String, label: String },
    TurnStarted,
    TurnEnded(TurnEnd),
    Notice { error: bool, text: String },
    /// How much of the model's context the chat fills.
    Usage { tokens: u64, window: Option<u64> },
    /// The agent's own id for the message the person sent last: what going
    /// back to before that message names it by.
    UserId(String),
    /// What going back to before `message` would undo in the files, from a
    /// trial run. None when the files cannot be put back, or none changed.
    FilesSince {
        message: String,
        files: Option<FilesSince>,
    },
    /// Whether the agent went back to before a message, or why not.
    Rewound(Result<(), String>),
    /// The agent would not go back yet: a turn is running, or about to.
    RewindBusy,
    /// The models the agent can run the chat with.
    Models(Vec<Model>),
    /// The commands the agent lists for `/`, in its order.
    Commands(Vec<super::commands::Command>),
    /// The model the chat runs on now, as the agent names it.
    Model(String),
    /// How hard the model thinks now, as the agent names the level.
    Effort(String),
    /// The agent asked for a file to be shown in the viewer, as a click on
    /// it in the chat would show it.
    OpenFile(super::tools::Opening),
}

/// A model an agent offers to run a chat with.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    /// What the agent is told to switch to.
    pub id: String,
    /// What the agent calls it once running, as Claude Code turns an alias
    /// such as `sonnet` into a full name.
    pub resolved: String,
    pub name: String,
    pub description: String,
    /// One of the older models, kept out of the way.
    pub more: bool,
    /// How hard it can be asked to think, from least to most, as the agent
    /// names the levels; none when it cannot be asked.
    pub efforts: Vec<String>,
    /// The level it thinks at unless asked otherwise, where the agent says.
    pub default_effort: Option<String>,
}

/// What to call a level of thinking on screen.
pub fn effort_name(effort: &str) -> String {
    match effort {
        "none" => "None".into(),
        "minimal" => "Minimal".into(),
        "low" => "Low".into(),
        "medium" => "Medium".into(),
        "high" => "High".into(),
        "xhigh" => "Extra high".into(),
        "max" => "Max".into(),
        "ultra" => "Ultra".into(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        }
    }
}

/// The model among `models` that `running` names: by the name it runs
/// under, then by what it is asked for by, then either without a suffix
/// such as `[1m]`.
pub fn model_named<'a>(models: &'a [Model], running: &str) -> Option<&'a Model> {
    fn bare(name: &str) -> &str {
        name.split('[').next().unwrap_or(name)
    }
    models
        .iter()
        .find(|model| model.resolved == running)
        .or_else(|| models.iter().find(|model| model.id == running))
        .or_else(|| {
            models
                .iter()
                .find(|model| bare(&model.resolved) == bare(running) || bare(&model.id) == bare(running))
        })
}

/// The files changed since a message, and the lines added and taken out.
#[derive(Clone, Debug, PartialEq)]
pub struct FilesSince {
    pub files: usize,
    pub insertions: u64,
    pub deletions: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    User(String),
    Text(Text),
    Thinking(Thinking),
    Tool(Tool),
    Ask(Ask),
    Notice { error: bool, text: String },
    TurnEnd(TurnEnd),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    pub id: String,
    pub text: String,
    pub streaming: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Thinking {
    pub id: String,
    pub text: String,
    pub streaming: bool,
    /// When it began, if it was watched live.
    pub started: Option<Instant>,
    /// How long it took, once over.
    pub seconds: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    Read,
    Edit,
    Create,
    Delete,
    Command,
    Search,
    List,
    Fetch,
    WebSearch,
    Task,
    Todo,
    Plan,
    Question,
    /// A file shown in Nexus's viewer.
    Open,
    Mcp,
    Other,
}

impl ToolKind {
    /// What the tool did, or is doing.
    pub fn verb(self, running: bool) -> &'static str {
        let (done, doing) = match self {
            ToolKind::Read => ("Read", "Reading"),
            ToolKind::Edit => ("Edited", "Editing"),
            ToolKind::Create => ("Created", "Creating"),
            ToolKind::Delete => ("Deleted", "Deleting"),
            ToolKind::Command => ("Ran", "Running"),
            ToolKind::Search => ("Searched", "Searching"),
            ToolKind::List => ("Listed", "Listing"),
            ToolKind::Fetch => ("Fetched", "Fetching"),
            ToolKind::WebSearch => ("Searched the web for", "Searching the web for"),
            ToolKind::Task => ("Agent", "Agent"),
            ToolKind::Todo => ("To-dos", "To-dos"),
            ToolKind::Plan => ("Plan", "Planning"),
            ToolKind::Question => ("Asked", "Asking"),
            ToolKind::Open => ("Opened", "Opening"),
            ToolKind::Mcp => ("Called", "Calling"),
            ToolKind::Other => ("Used", "Using"),
        };
        if running {
            doing
        } else {
            done
        }
    }

    /// Whether the tool changes a file.
    pub fn edits(self) -> bool {
        matches!(self, ToolKind::Edit | ToolKind::Create | ToolKind::Delete)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Done,
    Failed,
    /// The person said no, or the turn was stopped before it ran.
    Stopped,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub id: String,
    pub kind: ToolKind,
    /// The tool's own name, for tools that have no kind of their own.
    pub name: String,
    /// What the tool is used on: a path, command, query or address.
    pub subject: String,
    /// What else is worth a glance: a line range, a description.
    pub detail: String,
    pub status: ToolStatus,
    pub output: String,
    pub diff: Option<FileDiff>,
    pub todos: Vec<Todo>,
    /// Steps taken by a sub-agent working on this call.
    pub steps: usize,
    /// The file a file tool works on, so it can be opened.
    pub path: Option<PathBuf>,
    /// The text of that file before the call changed it, when the agent
    /// said: empty for a file it created.
    pub original: Option<Arc<str>>,
}

impl Tool {
    pub fn new(id: impl Into<String>, kind: ToolKind, name: impl Into<String>) -> Self {
        Tool {
            id: id.into(),
            kind,
            name: name.into(),
            subject: String::new(),
            detail: String::new(),
            status: ToolStatus::Running,
            output: String::new(),
            diff: None,
            todos: Vec::new(),
            steps: 0,
            path: None,
            original: None,
        }
    }

    /// Sets the file the tool works on, shown relative to `cwd`.
    pub fn on_file(mut self, path: &str, cwd: &Path) -> Self {
        if !path.is_empty() {
            let path = cwd.join(path);
            self.subject = shown_path(&path, cwd);
            self.path = Some(path);
        }
        self
    }

    pub fn with_subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = subject.into();
        self
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    pub fn finished(mut self, ok: bool) -> Self {
        self.status = if ok {
            ToolStatus::Done
        } else {
            ToolStatus::Failed
        };
        self
    }
}

/// `path` as it is best shown to someone working in `cwd`.
pub fn shown_path(path: &Path, cwd: &Path) -> String {
    match path.strip_prefix(cwd) {
        Ok(inside) if !inside.as_os_str().is_empty() => inside.to_string_lossy().into_owned(),
        _ => crate::home::display_path(path),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodoState {
    Pending,
    Active,
    Done,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Todo {
    pub text: String,
    pub state: TodoState,
}

impl TodoState {
    /// Reads the states both agents use.
    pub fn parse(state: &str) -> Self {
        match state {
            "completed" | "done" => TodoState::Done,
            "in_progress" | "inProgress" | "active" => TodoState::Active,
            _ => TodoState::Pending,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Context,
    Added,
    Removed,
    /// Lines left out between two parts of a change.
    Gap,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiffLine {
    pub kind: LineKind,
    pub text: String,
    /// The line's number in the new text (in the old one, when removed).
    pub number: Option<u32>,
}

/// Unchanged lines kept on each side of a change.
const CONTEXT_LINES: usize = 3;

/// The lines a change to one file adds and removes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileDiff {
    pub lines: Vec<DiffLine>,
    pub added: usize,
    pub removed: usize,
    /// More lines changed than are kept.
    pub truncated: bool,
}

impl FileDiff {
    fn push(&mut self, kind: LineKind, text: &str, number: Option<u32>) {
        debug_assert!(kind != LineKind::Gap || text.is_empty());
        match kind {
            LineKind::Added => self.added += 1,
            LineKind::Removed => self.removed += 1,
            _ => {}
        }
        if self.lines.len() >= MAX_DIFF_LINES {
            self.truncated = true;
            return;
        }
        self.lines.push(DiffLine {
            kind,
            text: text.trim_end_matches('\r').to_string(),
            number,
        });
    }

    /// A whole new file.
    pub fn created(text: &str) -> Self {
        let mut diff = FileDiff::default();
        for (index, line) in lines_of(text).enumerate() {
            diff.push(LineKind::Added, line, Some(index as u32 + 1));
        }
        diff
    }

    /// A file that was deleted.
    pub fn deleted(text: &str) -> Self {
        let mut diff = FileDiff::default();
        for (index, line) in lines_of(text).enumerate() {
            diff.push(LineKind::Removed, line, Some(index as u32 + 1));
        }
        diff
    }

    /// The change from `old` to `new`, two pieces of text from somewhere in
    /// a file, so without line numbers. Lines that stay the same are kept
    /// only near the lines that change.
    pub fn between(old: &str, new: &str) -> Self {
        let old: Vec<&str> = lines_of(old).collect();
        let new: Vec<&str> = lines_of(new).collect();
        let mut diff = FileDiff::default();
        let Some(rows) = crate::diff::diff_lines(&old, &new) else {
            return diff;
        };
        let rows: Vec<(LineKind, &str)> = rows
            .rows
            .iter()
            .map(|row| {
                let index = row.index as usize;
                match row.kind {
                    crate::diff::RowKind::Same => (LineKind::Context, new[index]),
                    crate::diff::RowKind::Added => (LineKind::Added, new[index]),
                    crate::diff::RowKind::Removed => (LineKind::Removed, old[index]),
                }
            })
            .collect();
        let changed: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, (kind, _))| *kind != LineKind::Context)
            .map(|(index, _)| index)
            .collect();
        let near = |index: usize| {
            changed
                .iter()
                .any(|&change| change.abs_diff(index) <= CONTEXT_LINES)
        };
        let mut skipped = false;
        for (index, (kind, text)) in rows.iter().enumerate() {
            if *kind == LineKind::Context && !near(index) {
                skipped = true;
                continue;
            }
            // A gap only between kept lines, not before the first.
            if std::mem::take(&mut skipped) && !diff.lines.is_empty() {
                diff.push(LineKind::Gap, "", None);
            }
            diff.push(*kind, text, None);
        }
        diff
    }

    /// A unified diff: `@@ -a,b +c,d @@` headers over ` `, `+` and `-` lines.
    pub fn unified(text: &str) -> Self {
        let mut diff = FileDiff::default();
        let (mut old, mut new) = (0u32, 0u32);
        let mut seen_hunk = false;
        for line in text.lines() {
            if let Some(header) = line.strip_prefix("@@") {
                if let Some((old_start, new_start)) = hunk_starts(header) {
                    if seen_hunk {
                        diff.push(LineKind::Gap, "", None);
                    }
                    seen_hunk = true;
                    old = old_start;
                    new = new_start;
                }
                continue;
            }
            if !seen_hunk || line.starts_with("\\ ") {
                // File headers (`---`, `+++`, `diff --git`) and notes.
                continue;
            }
            match line.as_bytes().first() {
                Some(b'+') => {
                    diff.push(LineKind::Added, &line[1..], Some(new));
                    new += 1;
                }
                Some(b'-') => {
                    diff.push(LineKind::Removed, &line[1..], Some(old));
                    old += 1;
                }
                _ => {
                    let text = line.strip_prefix(' ').unwrap_or(line);
                    diff.push(LineKind::Context, text, Some(new));
                    old += 1;
                    new += 1;
                }
            }
        }
        diff
    }

    /// Hunks of `(old start, new start, lines)`, each line marked with
    /// ` `, `+` or `-`, as Claude Code reports a change.
    pub fn hunks<'a>(hunks: impl IntoIterator<Item = (u32, u32, Vec<&'a str>)>) -> Self {
        let mut diff = FileDiff::default();
        for (index, (old_start, new_start, lines)) in hunks.into_iter().enumerate() {
            if index > 0 {
                diff.push(LineKind::Gap, "", None);
            }
            let (mut old, mut new) = (old_start, new_start);
            for line in lines {
                match line.as_bytes().first() {
                    Some(b'+') => {
                        diff.push(LineKind::Added, &line[1..], Some(new));
                        new += 1;
                    }
                    Some(b'-') => {
                        diff.push(LineKind::Removed, &line[1..], Some(old));
                        old += 1;
                    }
                    Some(b'\\') => {}
                    _ => {
                        diff.push(LineKind::Context, line.get(1..).unwrap_or(""), Some(new));
                        old += 1;
                        new += 1;
                    }
                }
            }
        }
        diff
    }
}

/// The lines of `text`, without a last empty one after a final line break.
fn lines_of(text: &str) -> impl Iterator<Item = &str> {
    text.strip_suffix('\n').unwrap_or(text).split('\n').filter({
        let empty = text.is_empty();
        move |_| !empty
    })
}

/// The first old and new line numbers of a hunk header's ` -a,b +c,d @@`.
fn hunk_starts(header: &str) -> Option<(u32, u32)> {
    let mut words = header.split_whitespace();
    let start = |word: Option<&str>, sign: char| -> Option<u32> {
        let range = word?.strip_prefix(sign)?;
        range.split(',').next()?.parse().ok()
    };
    let old = start(words.next(), '-')?;
    let new = start(words.next(), '+')?;
    Some((old, new))
}

/// A question the agent waits on: may it use a tool, or which option.
#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    /// What the answer is sent back as.
    pub request: String,
    pub title: String,
    /// The command, file or reason the question is about.
    pub detail: String,
    pub choices: Vec<Choice>,
    /// Questions the agent asks the person, each with options to pick.
    pub questions: Vec<Question>,
    /// What was chosen, once something was.
    pub answered: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub label: String,
    pub answer: Answer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Allow,
    /// Allow this, and the like of it from now on.
    AlwaysAllow,
    Deny,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub text: String,
    pub header: String,
    pub options: Vec<String>,
    pub multiple: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnEnd {
    pub seconds: Option<f64>,
    pub cost: Option<f64>,
    /// The turn was stopped before it finished.
    pub stopped: bool,
    pub error: Option<String>,
}

/// The conversation so far.
#[derive(Default)]
pub struct Transcript {
    pub entries: Vec<Entry>,
    /// Where each reply, tool call and question is, by its id.
    by_id: HashMap<String, usize>,
    /// The agent's own ids for the person's messages, by entry.
    user_ids: HashMap<usize, String>,
    /// The first entry changed since the view last looked.
    dirty_from: Option<usize>,
    pub working: bool,
}

impl Transcript {
    /// The first entry that changed since the last call, if any did.
    pub fn take_dirty(&mut self) -> Option<usize> {
        self.dirty_from.take()
    }

    fn touch(&mut self, index: usize) {
        self.dirty_from = Some(self.dirty_from.map_or(index, |from| from.min(index)));
    }

    fn push(&mut self, id: Option<&str>, entry: Entry) -> usize {
        let index = self.entries.len();
        self.entries.push(entry);
        if let Some(id) = id {
            self.by_id.insert(id.to_string(), index);
        }
        self.touch(index);
        index
    }

    fn find(&self, id: &str) -> Option<usize> {
        self.by_id.get(id).copied()
    }

    /// Adds what the person just sent, with the agent's id for it if Nexus
    /// chose that id itself.
    pub fn add_user(&mut self, text: &str, id: Option<String>) {
        let index = self.push(None, Entry::User(text.to_string()));
        if let Some(id) = id {
            self.user_ids.insert(index, id);
        }
    }

    /// The agent's id for the person's message at `index`, once known.
    pub fn user_id(&self, index: usize) -> Option<&str> {
        self.user_ids.get(&index).map(String::as_str)
    }

    /// The agent's id for the person's latest message that has one.
    pub fn last_user_id(&self) -> Option<&str> {
        self.user_ids
            .iter()
            .max_by_key(|(index, _)| **index)
            .map(|(_, id)| id.as_str())
    }

    /// Whether the person's message at `index` can be changed and sent
    /// again: the agent has named it, and it began its own turn rather
    /// than joining one already going.
    pub fn can_edit(&self, index: usize) -> bool {
        let Some(id) = self.user_id(index) else {
            return false;
        };
        !self
            .user_ids
            .iter()
            .any(|(other, other_id)| *other < index && other_id == id)
    }

    /// Drops the entry at `index` and everything after it, as when the chat
    /// goes back to before a message.
    pub fn cut(&mut self, index: usize) {
        if index >= self.entries.len() {
            return;
        }
        self.entries.truncate(index);
        self.by_id.retain(|_, at| *at < index);
        self.user_ids.retain(|at, _| *at < index);
        self.working = false;
        self.touch(index);
    }

    pub fn apply(&mut self, update: Update) {
        match update {
            Update::Session { .. }
            | Update::Title(_)
            | Update::Usage { .. }
            | Update::RetryLater
            | Update::FilesSince { .. }
            | Update::Rewound(_)
            | Update::RewindBusy
            | Update::Models(_)
            | Update::Commands(_)
            | Update::Model(_)
            | Update::Effort(_)
            | Update::OpenFile(_) => {}
            Update::UserId(id) => {
                // The latest of the person's messages, if it has no id yet.
                let latest = self
                    .entries
                    .iter()
                    .rposition(|entry| matches!(entry, Entry::User(_)));
                if let Some(index) = latest {
                    self.user_ids.entry(index).or_insert(id);
                }
            }
            Update::User(text) => {
                self.push(None, Entry::User(text));
            }
            Update::TextDelta { id, text } => match self.find(&id) {
                Some(index) => {
                    if let Entry::Text(entry) = &mut self.entries[index] {
                        entry.text.push_str(&text);
                        entry.streaming = true;
                    }
                    self.touch(index);
                }
                None => {
                    let entry = Entry::Text(Text {
                        id: id.clone(),
                        text,
                        streaming: true,
                    });
                    self.push(Some(&id), entry);
                }
            },
            Update::Text { id, text } => match self.find(&id) {
                Some(index) => {
                    if let Entry::Text(entry) = &mut self.entries[index] {
                        if !text.is_empty() {
                            entry.text = text;
                        }
                        entry.streaming = false;
                    }
                    self.touch(index);
                }
                None if text.trim().is_empty() => {}
                None => {
                    let entry = Entry::Text(Text {
                        id: id.clone(),
                        text,
                        streaming: false,
                    });
                    self.push(Some(&id), entry);
                }
            },
            Update::ThinkingDelta { id, text } => match self.find(&id) {
                Some(index) => {
                    if let Entry::Thinking(entry) = &mut self.entries[index] {
                        entry.text.push_str(&text);
                    }
                    self.touch(index);
                }
                None => {
                    let entry = Entry::Thinking(Thinking {
                        id: id.clone(),
                        text,
                        streaming: true,
                        started: Some(Instant::now()),
                        seconds: None,
                    });
                    self.push(Some(&id), entry);
                }
            },
            Update::Thinking { id, text } => match self.find(&id) {
                Some(index) => {
                    if let Entry::Thinking(entry) = &mut self.entries[index] {
                        if !text.trim().is_empty() {
                            entry.text = text;
                        }
                        finish_thinking(entry);
                    }
                    self.touch(index);
                }
                None => {
                    let entry = Entry::Thinking(Thinking {
                        id: id.clone(),
                        text,
                        streaming: false,
                        started: None,
                        seconds: None,
                    });
                    self.push(Some(&id), entry);
                }
            },
            Update::Finish(id) => {
                if let Some(index) = self.find(&id) {
                    match &mut self.entries[index] {
                        Entry::Text(entry) => entry.streaming = false,
                        Entry::Thinking(entry) => finish_thinking(entry),
                        _ => {}
                    }
                    self.touch(index);
                }
            }
            Update::Tool(tool) => match self.find(&tool.id) {
                Some(index) => {
                    if let Entry::Tool(entry) = &mut self.entries[index] {
                        merge_tool(entry, tool);
                    }
                    self.touch(index);
                }
                None => {
                    let id = tool.id.clone();
                    self.push(Some(&id), Entry::Tool(tool));
                }
            },
            Update::ToolOutput { id, text } => {
                if let Some(index) = self.find(&id) {
                    if let Entry::Tool(entry) = &mut self.entries[index] {
                        push_capped(&mut entry.output, &text);
                    }
                    self.touch(index);
                }
            }
            Update::Original { id, text } => {
                if let Some(index) = self.find(&id) {
                    if let Entry::Tool(entry) = &mut self.entries[index] {
                        entry.original = Some(text.into());
                    }
                }
            }
            Update::ToolDone {
                id,
                ok,
                output,
                diff,
                detail,
            } => {
                if let Some(index) = self.find(&id) {
                    if let Entry::Tool(entry) = &mut self.entries[index] {
                        entry.status = if ok {
                            ToolStatus::Done
                        } else {
                            ToolStatus::Failed
                        };
                        if let Some(output) = output {
                            entry.output.clear();
                            push_capped(&mut entry.output, &output);
                        }
                        if let Some(diff) = diff {
                            // Writing over a file that had lines in it
                            // changes the file rather than creating it.
                            let had_lines = diff.lines.iter().any(|line| line.kind != LineKind::Added);
                            if entry.kind == ToolKind::Create && had_lines {
                                entry.kind = ToolKind::Edit;
                            }
                            entry.diff = Some(diff);
                        }
                        if let Some(detail) = detail {
                            entry.detail = detail;
                        }
                    }
                    self.touch(index);
                }
            }
            Update::SubagentStep { parent } => {
                if let Some(index) = self.find(&parent) {
                    if let Entry::Tool(entry) = &mut self.entries[index] {
                        entry.steps += 1;
                    }
                    self.touch(index);
                }
            }
            Update::Todos { id, todos } => {
                let mut tool = Tool::new(id, ToolKind::Todo, "Todos");
                tool.todos = todos;
                tool.status = ToolStatus::Done;
                self.apply(Update::Tool(tool));
            }
            Update::Ask(ask) => {
                let id = ask_id(&ask.request);
                self.push(Some(&id), Entry::Ask(ask));
            }
            Update::Answered { request, label } => {
                if let Some(index) = self.find(&ask_id(&request)) {
                    if let Entry::Ask(ask) = &mut self.entries[index] {
                        ask.answered.get_or_insert(label);
                    }
                    self.touch(index);
                }
            }
            Update::TurnStarted => self.working = true,
            Update::TurnEnded(end) => {
                self.working = false;
                self.settle(end.stopped);
                if end.seconds.is_some() || end.error.is_some() || end.stopped {
                    self.push(None, Entry::TurnEnd(end));
                }
            }
            Update::Notice { error, text } => {
                self.push(None, Entry::Notice { error, text });
            }
        }
    }

    /// Ends whatever is still streaming or running when a turn is over.
    fn settle(&mut self, stopped: bool) {
        for index in 0..self.entries.len() {
            let changed = match &mut self.entries[index] {
                Entry::Text(text) if text.streaming => {
                    text.streaming = false;
                    true
                }
                Entry::Thinking(thinking) if thinking.streaming => {
                    finish_thinking(thinking);
                    true
                }
                Entry::Tool(tool) if tool.status == ToolStatus::Running => {
                    tool.status = if stopped {
                        ToolStatus::Stopped
                    } else {
                        ToolStatus::Done
                    };
                    true
                }
                Entry::Ask(ask) if ask.answered.is_none() => {
                    ask.answered = Some("No answer".into());
                    true
                }
                _ => false,
            };
            if changed {
                self.touch(index);
            }
        }
    }

    /// Whether a question is waiting on the person.
    pub fn waiting_on_answer(&self) -> bool {
        self.entries
            .iter()
            .rev()
            .any(|entry| matches!(entry, Entry::Ask(ask) if ask.answered.is_none()))
    }

    /// The changes to files that were made, in the order they were made.
    fn made_edits(&self) -> impl Iterator<Item = (&Tool, &PathBuf, &FileDiff)> {
        self.entries.iter().filter_map(|entry| match entry {
            Entry::Tool(tool) if tool.kind.edits() && tool.status == ToolStatus::Done => {
                Some((tool, tool.path.as_ref()?, tool.diff.as_ref()?))
            }
            _ => None,
        })
    }

    /// How many changes to files have been made, to notice another.
    pub fn edit_count(&self) -> usize {
        self.made_edits().count()
    }

    /// Whether the chat has changed the file at `path`.
    pub fn changed(&self, path: &Path) -> bool {
        let path = crate::links::normalize(path);
        self.made_edits()
            .any(|(_, changed, _)| crate::links::normalize(changed) == path)
    }

    /// What the chat did to the file at `path`: its text before the first
    /// change, when the agent said, and each change made since.
    pub fn edits_to(&self, path: &Path) -> FileEdits {
        let path = crate::links::normalize(path);
        let mut edits = FileEdits::default();
        let edits_here = self
            .made_edits()
            .filter(|(_, changed, _)| crate::links::normalize(changed) == path);
        for (tool, _, diff) in edits_here {
            if edits.diffs.is_empty() {
                edits.original = tool.original.clone();
            }
            edits.diffs.push(diff.clone());
        }
        edits
    }

    /// The files changed so far, each with its lines added and removed, in
    /// the order they were first changed.
    pub fn changed_files(&self) -> Vec<(PathBuf, String, usize, usize)> {
        let mut files: Vec<(PathBuf, String, usize, usize)> = Vec::new();
        for entry in &self.entries {
            let Entry::Tool(tool) = entry else { continue };
            if !tool.kind.edits() || tool.status == ToolStatus::Failed {
                continue;
            }
            let (Some(path), Some(diff)) = (&tool.path, &tool.diff) else {
                continue;
            };
            match files.iter_mut().find(|file| &file.0 == path) {
                Some(file) => {
                    file.2 += diff.added;
                    file.3 += diff.removed;
                }
                None => files.push((path.clone(), tool.subject.clone(), diff.added, diff.removed)),
            }
        }
        files
    }
}

fn ask_id(request: &str) -> String {
    format!("ask:{request}")
}

fn finish_thinking(thinking: &mut Thinking) {
    thinking.streaming = false;
    if thinking.seconds.is_none() {
        thinking.seconds = thinking.started.map(|started| started.elapsed().as_secs());
    }
}

/// Folds what is newly known about a tool call into what was known.
fn merge_tool(entry: &mut Tool, tool: Tool) {
    entry.kind = tool.kind;
    entry.name = tool.name;
    if !tool.subject.is_empty() {
        entry.subject = tool.subject;
    }
    if !tool.detail.is_empty() {
        entry.detail = tool.detail;
    }
    if tool.diff.is_some() {
        entry.diff = tool.diff;
    }
    if !tool.todos.is_empty() || entry.kind == ToolKind::Todo {
        entry.todos = tool.todos;
    }
    if tool.path.is_some() {
        entry.path = tool.path;
    }
    if tool.original.is_some() {
        entry.original = tool.original;
    }
    if !tool.output.is_empty() {
        entry.output = tool.output;
    }
    // A result that already came in is not undone by a late description.
    if entry.status == ToolStatus::Running {
        entry.status = tool.status;
    }
}

fn push_capped(out: &mut String, text: &str) {
    if out.len() >= MAX_OUTPUT {
        return;
    }
    let room = MAX_OUTPUT - out.len();
    if text.len() <= room {
        out.push_str(text);
    } else {
        let mut end = room;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        out.push_str(&text[..end]);
        out.push_str("\n…");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_of_thinking_read_as_words() {
        assert_eq!(effort_name("xhigh"), "Extra high");
        assert_eq!(effort_name("medium"), "Medium");
        // One neither agent named before is still readable.
        assert_eq!(effort_name("extreme"), "Extreme");
    }

    #[test]
    fn the_running_model_is_found_by_any_of_its_names() {
        let model = |id: &str, resolved: &str| Model {
            id: id.into(),
            resolved: resolved.into(),
            name: id.to_uppercase(),
            description: String::new(),
            more: false,
            ..Default::default()
        };
        let models = [
            model("opus", "claude-opus-5-5"),
            model("sonnet", "claude-sonnet-5-5"),
            model("sonnet[1m]", "claude-sonnet-5-5[1m]"),
        ];
        let found = |running: &str| model_named(&models, running).map(|model| model.id.as_str());
        assert_eq!(found("claude-sonnet-5-5"), Some("sonnet"));
        assert_eq!(found("claude-sonnet-5-5[1m]"), Some("sonnet[1m]"));
        assert_eq!(found("opus"), Some("opus"));
        assert_eq!(found("claude-opus-5-5[1m]"), Some("opus"));
        assert_eq!(found("claude-haiku-5-5"), None);
    }

    fn texts(transcript: &Transcript) -> Vec<String> {
        transcript
            .entries
            .iter()
            .map(|entry| match entry {
                Entry::User(text) => format!("user: {text}"),
                Entry::Text(text) => format!("text: {}", text.text),
                Entry::Thinking(thinking) => format!("thinking: {}", thinking.text),
                Entry::Tool(tool) => format!("tool {:?}: {}", tool.status, tool.subject),
                Entry::Ask(ask) => format!("ask: {}", ask.title),
                Entry::Notice { text, .. } => format!("notice: {text}"),
                Entry::TurnEnd(_) => "end".into(),
            })
            .collect()
    }

    #[test]
    fn replies_stream_in_and_are_replaced_by_their_final_text() {
        let mut transcript = Transcript::default();
        transcript.add_user("hi", None);
        transcript.apply(Update::TextDelta {
            id: "a".into(),
            text: "Hel".into(),
        });
        transcript.apply(Update::TextDelta {
            id: "a".into(),
            text: "lo".into(),
        });
        assert_eq!(texts(&transcript), ["user: hi", "text: Hello"]);
        assert_eq!(transcript.take_dirty(), Some(0));
        assert_eq!(transcript.take_dirty(), None);

        transcript.apply(Update::Text {
            id: "a".into(),
            text: "Hello there".into(),
        });
        assert_eq!(texts(&transcript), ["user: hi", "text: Hello there"]);
        assert_eq!(transcript.take_dirty(), Some(1));
        assert!(matches!(&transcript.entries[1], Entry::Text(text) if !text.streaming));
    }

    #[test]
    fn tool_calls_merge_and_finish() {
        let cwd = Path::new("/work");
        let mut transcript = Transcript::default();
        transcript.apply(Update::Tool(Tool::new("t1", ToolKind::Other, "Edit")));
        let described = Tool::new("t1", ToolKind::Edit, "Edit").on_file("/work/src/a.rs", cwd);
        transcript.apply(Update::Tool(described));
        transcript.apply(Update::ToolDone {
            id: "t1".into(),
            ok: true,
            output: None,
            diff: Some(FileDiff::between("a\nb\n", "a\nc\n")),
            detail: None,
        });
        let Entry::Tool(tool) = &transcript.entries[0] else {
            panic!("not a tool")
        };
        assert_eq!(tool.kind, ToolKind::Edit);
        assert_eq!(tool.subject, "src/a.rs");
        assert_eq!(tool.status, ToolStatus::Done);
        let diff = tool.diff.as_ref().unwrap();
        assert_eq!((diff.added, diff.removed), (1, 1));
        assert_eq!(
            transcript.changed_files(),
            [(PathBuf::from("/work/src/a.rs"), "src/a.rs".to_string(), 1, 1)]
        );
    }

    #[test]
    fn a_files_edits_are_gathered_in_order_from_the_first() {
        let cwd = Path::new("/work");
        let edit = |id: &str, original: Option<&str>| {
            let mut tool = Tool::new(id, ToolKind::Edit, "Edit").on_file("a.rs", cwd);
            tool.diff = Some(FileDiff::between("x\n", "y\n"));
            tool.original = original.map(Into::into);
            tool
        };
        let mut transcript = Transcript::default();
        transcript.apply(Update::Tool(edit("1", Some("first\n")).finished(true)));
        // Still running, failed, or to another file: none of them count.
        transcript.apply(Update::Tool(edit("2", None)));
        transcript.apply(Update::Tool(edit("3", None).finished(false)));
        let mut other = edit("4", Some("b\n")).finished(true);
        other.path = Some(cwd.join("b.rs"));
        transcript.apply(Update::Tool(other));
        transcript.apply(Update::Tool(edit("5", Some("later\n")).finished(true)));
        let edits = transcript.edits_to(&cwd.join("a.rs"));
        assert_eq!(edits.original.as_deref(), Some("first\n"));
        assert_eq!(edits.diffs.len(), 2);
        assert_eq!(transcript.edit_count(), 3);
        assert!(transcript.changed(&cwd.join("./a.rs")));
        assert!(!transcript.changed(&cwd.join("c.rs")));
        // The text from before is told apart from the result.
        transcript.apply(Update::Original { id: "2".into(), text: "z\n".into() });
        let Entry::Tool(tool) = &transcript.entries[1] else { panic!("not a tool") };
        assert_eq!(tool.original.as_deref(), Some("z\n"));
    }

    #[test]
    fn writing_over_a_file_is_an_edit() {
        let cwd = Path::new("/work");
        let mut transcript = Transcript::default();
        let write = |id: &str| Tool::new(id, ToolKind::Create, "Write").on_file("/work/a.py", cwd);
        transcript.apply(Update::Tool(write("new")));
        transcript.apply(Update::Tool(write("over")));
        let done = |id: &str, diff| Update::ToolDone {
            id: id.into(),
            ok: true,
            output: None,
            diff: Some(diff),
            detail: None,
        };
        transcript.apply(done("new", FileDiff::created("a\nb\n")));
        transcript.apply(done("over", FileDiff::between("a\nb\n", "a\nc\n")));
        let kinds: Vec<ToolKind> = transcript
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Tool(tool) => Some(tool.kind),
                _ => None,
            })
            .collect();
        assert_eq!(kinds, [ToolKind::Create, ToolKind::Edit]);
    }

    #[test]
    fn a_stopped_turn_settles_what_was_running() {
        let mut transcript = Transcript::default();
        transcript.apply(Update::TurnStarted);
        assert!(transcript.working);
        transcript.apply(Update::ThinkingDelta {
            id: "th".into(),
            text: "hmm".into(),
        });
        transcript.apply(Update::Tool(
            Tool::new("t", ToolKind::Command, "Bash").with_subject("sleep 9"),
        ));
        transcript.apply(Update::TurnEnded(TurnEnd {
            stopped: true,
            ..TurnEnd::default()
        }));
        assert!(!transcript.working);
        assert!(matches!(&transcript.entries[0], Entry::Thinking(t) if !t.streaming));
        assert!(matches!(&transcript.entries[1], Entry::Tool(t) if t.status == ToolStatus::Stopped));
        assert!(matches!(&transcript.entries[2], Entry::TurnEnd(end) if end.stopped));
    }

    #[test]
    fn questions_are_answered_once() {
        let mut transcript = Transcript::default();
        transcript.apply(Update::Ask(Ask {
            request: "r1".into(),
            title: "Allow Bash?".into(),
            detail: "rm -rf build".into(),
            choices: Vec::new(),
            questions: Vec::new(),
            answered: None,
        }));
        assert!(transcript.waiting_on_answer());
        transcript.apply(Update::Answered {
            request: "r1".into(),
            label: "Allowed".into(),
        });
        transcript.apply(Update::Answered {
            request: "r1".into(),
            label: "Later".into(),
        });
        assert!(!transcript.waiting_on_answer());
        assert!(matches!(&transcript.entries[0], Entry::Ask(ask) if ask.answered.as_deref() == Some("Allowed")));
    }

    #[test]
    fn changes_keep_only_the_lines_near_them() {
        let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        let new = old.replace("line 4\n", "line four\n").replace("line 16\n", "line sixteen\n");
        let diff = FileDiff::between(&old, &new);
        let shown: Vec<String> = diff
            .lines
            .iter()
            .map(|line| match line.kind {
                LineKind::Gap => "…".to_string(),
                LineKind::Added => format!("+{}", line.text),
                LineKind::Removed => format!("-{}", line.text),
                LineKind::Context => line.text.clone(),
            })
            .collect();
        assert_eq!((diff.added, diff.removed), (2, 2));
        assert_eq!(shown.first().map(String::as_str), Some("line 1"));
        assert_eq!(shown.iter().filter(|line| *line == "…").count(), 1, "{shown:?}");
        assert_eq!(shown.last().map(String::as_str), Some("line 19"), "{shown:?}");
        assert!(!shown.contains(&"line 10".to_string()), "{shown:?}");
    }

    #[test]
    fn unified_diffs_keep_their_line_numbers() {
        let diff = FileDiff::unified(
            "--- a/x\n+++ b/x\n@@ -3,3 +3,3 @@ fn main\n keep\n-old\n+new\n@@ -20,1 +20,2 @@\n same\n+more\n",
        );
        let shown: Vec<(LineKind, &str, Option<u32>)> = diff
            .lines
            .iter()
            .map(|line| (line.kind, line.text.as_str(), line.number))
            .collect();
        assert_eq!(
            shown,
            [
                (LineKind::Context, "keep", Some(3)),
                (LineKind::Removed, "old", Some(4)),
                (LineKind::Added, "new", Some(4)),
                (LineKind::Gap, "", None),
                (LineKind::Context, "same", Some(20)),
                (LineKind::Added, "more", Some(21)),
            ]
        );
        assert_eq!((diff.added, diff.removed), (2, 1));
    }

    #[test]
    fn claude_hunks_and_whole_files() {
        let diff = FileDiff::hunks([(1, 1, vec!["-hi", "+hello world", "+bye"])]);
        assert_eq!((diff.added, diff.removed), (2, 1));
        assert_eq!(diff.lines[1].number, Some(1));
        assert_eq!(diff.lines[2].number, Some(2));

        let created = FileDiff::created("a\nb\n");
        assert_eq!((created.added, created.removed), (2, 0));
        assert_eq!(FileDiff::created("").lines.len(), 0);
        assert_eq!(FileDiff::deleted("x").removed, 1);
    }

    #[test]
    fn long_output_is_capped() {
        let mut out = String::new();
        push_capped(&mut out, &"é".repeat(MAX_OUTPUT));
        assert!(out.len() <= MAX_OUTPUT + 4);
        assert!(out.ends_with('…'));
        let before = out.len();
        push_capped(&mut out, "more");
        assert_eq!(out.len(), before);
    }

    #[test]
    fn going_back_drops_a_message_and_all_that_came_after() {
        let mut transcript = Transcript::default();
        transcript.add_user("one", Some("u1".into()));
        transcript.apply(Update::Text { id: "r1".into(), text: "Reply one".into() });
        transcript.add_user("two", Some("u2".into()));
        transcript.apply(Update::TurnStarted);
        transcript.apply(Update::Text { id: "r2".into(), text: "Reply two".into() });
        assert_eq!(transcript.last_user_id(), Some("u2"));

        transcript.cut(2);
        assert_eq!(transcript.entries.len(), 2);
        assert!(!transcript.working);
        assert_eq!(transcript.last_user_id(), Some("u1"));
        // A reply with an id that was dropped starts afresh.
        transcript.apply(Update::Text { id: "r2".into(), text: "New".into() });
        assert!(matches!(&transcript.entries[2], Entry::Text(text) if text.text == "New"));
    }
}
