//! A Claude Code or Codex chat drawn as a page rather than a terminal: the
//! conversation as a scrolling list, with replies set as Markdown, thinking
//! folded away, each tool call on a row of its own, changes to files as
//! cards of added and removed lines, and a box at the bottom to type in.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedReceiver;
use futures::StreamExt as _;
use gpui::{
    actions, anchored, canvas, deferred, div, point, prelude::*, pulsating_between,
    relative, Animation, AnimationExt as _, AnyElement, App, ClipboardItem, Context, Corner,
    Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable, FontWeight, KeyBinding,
    ListAlignment, ListOffset, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PathBuilder, ScrollHandle, SharedString, StyledText, Subscription, Task, TextRun, WeakEntity,
    Window,
};

use super::attachments::{self, Quote};
use super::claude::{self, Claude};
use super::codex::{self, Codex};
use super::commands::{self, Command};
use super::models::{self, Catalog, Offer, AGENTS};
use super::process::{self, Output, Process};
use super::remote;
use super::style::{self, CONTENT_WIDTH};
use super::thread_find::{ThreadFind, ROWS_PER_ENTRY};
use super::transcript::{
    self, Answer, Ask, Entry, FileEdits, FilesSince, LineKind, Model, Thinking, TodoState, Tool,
    ToolKind, ToolStatus, Transcript, TurnEnd, Update,
};
use crate::assets::icon;
use crate::file_search::{self, Indexed};
use crate::file_tree::DraggedPath;
use crate::find::{FindBar, FindEvent, Found};
use crate::links::{self, LinkTarget};
use crate::markdown::{self, Document};
use crate::platform::keys;
use crate::scale::{self, px};
use crate::scrollbar::ListScrollbar;
use crate::selection::{self, Place, Selection};
use crate::sessions::Agent;
use crate::ssh::SshTarget;
use crate::terminal::Status;
use crate::text_input::{self, TextInput, TextInputEvent};
use crate::theme;

actions!(agent_view, [CopySelection, Interrupt, PreviousPrompt, NextPrompt]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(keys("cmd-c", "ctrl-c"), CopySelection, Some("AgentTranscript")),
        // As Terminal's ⌘↑ and ⌘↓ step from prompt to prompt.
        KeyBinding::new(keys("cmd-up", "ctrl-up"), PreviousPrompt, Some("AgentView")),
        KeyBinding::new(keys("cmd-down", "ctrl-down"), NextPrompt, Some("AgentView")),
    ]);
    // Elsewhere `Ctrl-C` copies; there it stops the agent when nothing is
    // selected to copy.
    if cfg!(target_os = "macos") {
        cx.bind_keys([KeyBinding::new("ctrl-c", Interrupt, Some("AgentView"))]);
    }
}

static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

/// Lines of a change shown before the rest is folded away.
const DIFF_PREVIEW_LINES: usize = 10;
/// Lines of a command's output shown while it runs.
const LIVE_OUTPUT_LINES: usize = 5;
/// How long to wait before asking again for what the agent refused for now.
const RETRY_AFTER: Duration = Duration::from_millis(500);
/// How many files the list for an `@` mention offers at once.
const MENTION_HITS: usize = 8;
/// How long the chat folder's files, listed for `@`, are trusted before
/// they are listed again: agents add and remove files all the time.
const FILES_LIFETIME: Duration = Duration::from_secs(30);
/// How long to wait for a turn stopped to go back to end before asking to
/// go back anyway, in case it ended unheard.
const REWIND_RETRY_AFTER: Duration = Duration::from_secs(2);
/// How many times going back is refused for a running turn, each stopped,
/// before the person is told it couldn't be done.
const REWIND_TRIES: usize = 5;

/// One of the person's earlier messages being changed.
struct Editing {
    entry: usize,
    /// The agent's id for the message.
    message: String,
    input: Entity<TextInput>,
    /// What going back would undo in the files.
    files: Preview,
    /// Asking whether to put the files back before sending.
    asking: bool,
    /// Sent before the agent said what it would undo in the files.
    submitted: bool,
    _subscription: Subscription,
}

/// What a trial run said going back would undo in the files.
enum Preview {
    Waiting,
    /// The files changed since, or None when none did or they cannot be put
    /// back.
    Ready(Option<FilesSince>),
}

/// A changed message waiting for the agent to go back to before the
/// original.
/// The list of files offered while an `@` mention is typed in the message
/// box.
struct Mentioning {
    /// The `@` and what is typed after it, in the message box's text.
    range: Range<usize>,
    /// The files whose paths hold what is typed, best first, as indexes
    /// into the chat's list of files.
    hits: Vec<usize>,
    /// The file chosen with the arrow keys.
    highlight: usize,
}

/// The list of commands offered while one is typed at the start of the
/// message box.
struct Commanding {
    /// The `/` and the word after it, in the message box's text.
    range: Range<usize>,
    /// The commands that word finds, best first.
    hits: Vec<Command>,
    /// The command chosen with the arrow keys.
    highlight: usize,
}

struct PendingEdit {
    entry: usize,
    message: String,
    text: String,
    /// Whether to put the files back too.
    revert: bool,
    /// Whether the agent has been asked yet; it is not while a turn it was
    /// told to stop is still ending.
    asked: bool,
    /// Times it was refused because a turn was running.
    busy: usize,
}

/// A new id for a message, in the form Claude Code expects: a random
/// (version 4) UUID. Uniqueness is all that matters, so the standard
/// library's randomly keyed hasher stands in for a random source.
fn new_message_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    static NEXT_MESSAGE: AtomicUsize = AtomicUsize::new(0);
    let state = std::collections::hash_map::RandomState::new();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or(0);
    let count = NEXT_MESSAGE.fetch_add(1, Ordering::Relaxed);
    let mut bytes = [0u8; 16];
    for (half, chunk) in bytes.chunks_mut(8).enumerate() {
        let mut hasher = state.build_hasher();
        hasher.write_usize(half);
        hasher.write_u128(now);
        hasher.write_usize(count);
        chunk.copy_from_slice(&hasher.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

pub struct AgentOptions {
    pub agent: Agent,
    /// The machine the agent runs on, when it is not this one: it is
    /// started there over `ssh`, and `cwd` is a folder there. With no
    /// folder named, the chat starts in the home folder there.
    pub remote: Option<SshTarget>,
    pub cwd: PathBuf,
    /// The chat to resume, rather than starting a new one.
    pub resume: Option<String>,
    pub title: Option<String>,
    /// The model picked for the chat, if one was; otherwise it runs on the
    /// agent's own default.
    pub model: Option<String>,
    /// How hard the model was picked to think, if a level was; otherwise
    /// it thinks at its own default.
    pub effort: Option<String>,
}

pub enum AgentEvent {
    TitleChanged,
    Open(LinkTarget),
    LinkMenu(gpui::Point<gpui::Pixels>, links::MenuLink),
    /// Show a file this chat changed, with the chat's changes marked in it.
    Review { path: PathBuf, line: Option<u32> },
    /// The agent asked for a file to be shown: shown as a click on it in
    /// the chat would show it, but leaving the keyboard where it is, as the
    /// person may be typing. `review` when the chat changed it.
    Show {
        path: PathBuf,
        line: Option<u32>,
        review: bool,
    },
    /// Start a new chat beside this one on `model` of `agent`: one of the
    /// other agent's models, picked once this chat had begun, which cannot
    /// carry the conversation over.
    NewChat { agent: Agent, model: String },
    /// `/new` was typed: put a new chat on the same model, and level of
    /// thinking, in this one's place. This one stays in the agent's own
    /// history, to be carried on from the list of chats.
    StartOver,
    /// Sign the agent in, on the machine the chat runs on: its own command
    /// for that is run in a terminal beside the chat.
    SignIn,
}

/// Types `words` into `input` at its cursor as words of their own: after a
/// space, unless the cursor starts the text or a space is already there,
/// and with a space after them.
fn insert_words(input: &mut TextInput, words: &str, cx: &mut Context<TextInput>) {
    let cursor = input.cursor();
    let before = &input.text()[..cursor];
    let gap = if before.is_empty() || before.ends_with(char::is_whitespace) { "" } else { " " };
    input.replace_range(cursor..cursor, &format!("{gap}{words} "), cx);
}

/// Whether `address` is a page on the web or someone to write to, rather
/// than one of the addresses that start a program or reach a file server.
fn is_web_address(address: &str) -> bool {
    let scheme = address.split_once(':').map(|(scheme, _)| scheme.to_ascii_lowercase());
    matches!(scheme.as_deref(), Some("http" | "https" | "mailto"))
}

/// What follows `/cd` in the message box, if that is what it holds.
fn cd_command(text: &str) -> Option<&str> {
    let rest = text.trim().strip_prefix("/cd")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

/// Whether what an agent said went wrong says it is not signed in, or
/// that its sign-in is no longer taken.
fn says_signed_out(text: &str) -> bool {
    let text = text.to_lowercase();
    [
        "/login",
        "not logged in",
        "not signed in",
        "logged out",
        "signed out",
        "log in again",
        "sign in again",
        "codex login",
        "failed to authenticate",
        "invalid api key",
        "authentication_error",
        "401 unauthorized",
        "session expired",
        "session has expired",
        "could not be refreshed",
        "token has expired",
        "token is expired",
        "token expired",
        "token was revoked",
        "token has been revoked",
        "refresh token",
    ]
    .iter()
    .any(|sign| text.contains(sign))
}

/// Whether the message box holds the command `/new`, or the agents' own
/// names for it, and nothing else.
fn is_new_command(text: &str) -> bool {
    matches!(text.trim(), "/new" | "/clear" | "/reset")
}

/// Which of the person's messages, the rows `prompts` in order, to bring to
/// the top of the view, which starts at row `top` (`partway` down it): the
/// nearest that starts above the view's top, going `up`, or below it, going
/// down. None when there is none that way.
fn prompt_to_jump_to(prompts: &[usize], top: usize, partway: bool, up: bool) -> Option<usize> {
    if up {
        prompts
            .iter()
            .rev()
            .copied()
            .find(|&row| row < top || (row == top && partway))
    } else {
        prompts.iter().copied().find(|&row| row > top)
    }
}

/// A row of the list of models.
#[derive(Clone, PartialEq)]
enum MenuRow {
    /// An agent's name, above its models.
    Heading(Agent),
    Model(Agent, Model),
    /// Shows or hides an agent's older models.
    More(Agent),
}

/// What the message box says before anything is typed.
fn placeholder(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "Ask Claude to build, fix or explain anything",
        Agent::Codex => "Ask Codex to build, fix or explain anything",
    }
}

enum Protocol {
    Claude(Claude),
    Codex(Codex),
}

impl Protocol {
    /// `here` says the agent runs on this machine, where the files it
    /// names can be opened: only then is it offered Nexus's own tools.
    fn new(agent: Agent, cwd: &Path, resume: Option<String>, here: bool) -> Self {
        match agent {
            Agent::Claude => {
                let mut claude = Claude::new(cwd.to_path_buf());
                if here {
                    claude.offer_tools();
                }
                Protocol::Claude(claude)
            }
            Agent::Codex => {
                let mut codex = Codex::new(cwd.to_path_buf(), resume);
                if here {
                    codex.offer_tools();
                }
                Protocol::Codex(codex)
            }
        }
    }

    /// The commands `agent` is known to list for `/` before it says: none
    /// for Claude Code, which says as it starts, and those of Codex's own
    /// that it carries out.
    fn commands(agent: Agent) -> Vec<Command> {
        match agent {
            Agent::Claude => Vec::new(),
            Agent::Codex => commands::codex(),
        }
    }

    /// The first lines to send, with the model and the level of thinking
    /// picked for the chat.
    fn start(&mut self, model: Option<&str>, effort: Option<&str>) -> Vec<String> {
        match self {
            Protocol::Claude(claude) => claude.start(model, effort),
            Protocol::Codex(codex) => codex.start(model, effort),
        }
    }

    /// The chat's past is already on the page: it is not to be sent again.
    /// Claude Code's is read from its log, which is then left unread.
    fn skip_history(&mut self) {
        if let Protocol::Codex(codex) = self {
            codex.skip_history();
        }
    }

    /// The folder the agent turned out to run in, learned before anything
    /// was sent to it.
    fn set_cwd(&mut self, cwd: &Path) {
        match self {
            Protocol::Claude(claude) => claude.set_cwd(cwd.to_path_buf()),
            Protocol::Codex(codex) => codex.set_cwd(cwd.to_path_buf()),
        }
    }

    /// Has the model think at `effort` from the next reply on, or at its
    /// own default for none.
    fn set_effort(&mut self, effort: Option<&str>) -> Vec<String> {
        match self {
            Protocol::Claude(claude) => claude.set_effort(effort),
            Protocol::Codex(codex) => {
                codex.set_effort(effort);
                Vec::new()
            }
        }
    }

    /// Runs the chat on `model` from the next reply on.
    fn set_model(&mut self, model: &str) -> Vec<String> {
        match self {
            Protocol::Claude(claude) => claude.set_model(model),
            Protocol::Codex(codex) => {
                codex.set_model(model);
                Vec::new()
            }
        }
    }

    /// Sends a message. Claude Code is told the message's id, `id`; Codex
    /// names it by the turn it starts.
    fn send(&mut self, text: &str, id: &str) -> Vec<String> {
        match self {
            Protocol::Claude(claude) => claude.send(text, id),
            Protocol::Codex(codex) => codex.send(text),
        }
    }

    /// Whether a message's id is the one Nexus sends with it.
    fn names_messages(&self) -> bool {
        matches!(self, Protocol::Claude(_))
    }

    /// Asks what going back to before `message` would undo in the files.
    /// Codex cannot put files back, so it is not asked.
    fn preview_files(&mut self, message: &str) -> Vec<String> {
        match self {
            Protocol::Claude(claude) => claude.preview_files(message),
            Protocol::Codex(_) => Vec::new(),
        }
    }

    /// Goes back to before `message`, and first puts the files back as they
    /// were then if `files`.
    fn rewind(&mut self, message: &str, last_seen: Option<&str>, files: bool) -> Vec<String> {
        match self {
            Protocol::Claude(claude) => claude.rewind(message, last_seen, files),
            Protocol::Codex(codex) => codex.rewind(message),
        }
    }

    fn interrupt(&mut self) -> Vec<String> {
        match self {
            Protocol::Claude(claude) => claude.interrupt(),
            Protocol::Codex(codex) => codex.interrupt(),
        }
    }

    fn read_line(&mut self, line: &str) -> (Vec<Update>, Vec<String>) {
        match self {
            Protocol::Claude(claude) => claude.read_line(line),
            Protocol::Codex(codex) => codex.read_line(line),
        }
    }

    fn retry(&mut self) -> Vec<String> {
        match self {
            Protocol::Claude(_) => Vec::new(),
            Protocol::Codex(codex) => codex.retry(),
        }
    }

    fn answer(&mut self, request: &str, answer: Answer, picks: &[(String, String)]) -> Vec<String> {
        match self {
            Protocol::Claude(claude) => claude.answer(request, answer, picks),
            Protocol::Codex(codex) => codex.answer(request, answer),
        }
    }
}

#[derive(Clone, PartialEq)]
enum State {
    /// Finding the agent and starting it.
    Starting,
    Running,
    /// It exited, or never started; the text says why, if it failed.
    Exited(Option<String>),
}

/// A started agent.
struct Start {
    process: Process,
    receiver: UnboundedReceiver<Output>,
    /// The chat's past, to show, and its title.
    history: Option<(Vec<Update>, Option<String>)>,
    /// What the other machine said of where the agent runs, when it runs
    /// on one.
    arrival: Option<remote::Arrival>,
}

/// What a finished start produced.
type Started = Result<Start, String>;

/// Parsed replies keyed by entry, with source length, streaming state and
/// the generation of file links used when drawing the reply.
pub(super) type Documents = HashMap<usize, (usize, bool, usize, Rc<Document>)>;

pub struct AgentView {
    pub id: usize,
    pub agent: Agent,
    /// The machine the agent runs on, when it is not this one.
    remote: Option<SshTarget>,
    /// The person's home folder there, once the machine has said.
    remote_home: Option<PathBuf>,
    /// This chat's own name there, the same each time its agent is
    /// started: an agent of it left running there is found by it.
    remote_key: String,
    /// Whether the agent last said it is not signed in.
    signed_out: bool,
    cwd: PathBuf,
    /// The chat running here, once the agent has said which it is.
    pub session_id: Option<String>,
    title: Option<String>,
    /// How many tokens the context holds, and how many it can, once the
    /// agent has said.
    usage: Option<(u64, Option<u64>)>,
    /// The model the chat runs on, as the agent last named it.
    model: Option<String>,
    /// The model picked for the chat, which it is started on again.
    picked: Option<String>,
    /// How hard the model thinks, as the agent last said, and the level
    /// picked for the chat, which it is started with again.
    effort: Option<String>,
    picked_effort: Option<String>,
    /// Whether the list of models is open, the agents whose older models it
    /// shows, the row chosen with the arrow keys, and how it is scrolled.
    model_menu: bool,
    more_models: HashSet<Agent>,
    model_highlight: Option<MenuRow>,
    model_scroll: ScrollHandle,
    /// Whether the chat was opened to carry on with an earlier one.
    resumed: bool,
    /// Whether the pointer is on the button that opens the list, so a press
    /// there toggles the list rather than closing it and opening it again.
    model_button_hovered: bool,
    /// The `@` mention being typed, and the files offered for it.
    mentioning: Option<Mentioning>,
    /// The commands the agent lists for `/`, the `/` command being typed
    /// and those offered for it, whether Esc closed that list, and how it
    /// is scrolled.
    commands: Vec<Command>,
    commanding: Option<Commanding>,
    command_dismissed: bool,
    command_scroll: ScrollHandle,
    /// Where the `@` of a mention whose list Esc closed is, so that typing
    /// on does not open it again.
    mention_dismissed: Option<usize>,
    /// The files in the chat's folder that `@` offers, and that a reply
    /// may name without the folders they are in, listed when first wanted,
    /// and when they were.
    files: Arc<Vec<Indexed>>,
    file_names: Arc<file_search::Names>,
    files_listed: Option<Instant>,
    listing_files: bool,
    /// The transcript's own focus, for copying what is selected in it.
    focus_handle: FocusHandle,
    composer: Entity<TextInput>,
    list: ListState,
    /// The app's scale the list's rows were measured at.
    scale: f32,
    scrollbar: ListScrollbar,
    transcript: Transcript,
    protocol: Protocol,
    process: Option<Process>,
    state: State,
    /// Messages typed before the agent was running, with their ids.
    unsent: Vec<(String, String)>,
    /// Messages sent to an agent that has said nothing yet, to send again
    /// if it turns out it could not start.
    unheard: Vec<(String, String)>,
    /// One of the person's earlier messages being changed.
    editing: Option<Editing>,
    /// A changed message waiting for the agent to go back to before the
    /// original.
    pending_edit: Option<PendingEdit>,
    /// The message box is to take the cursor when next drawn.
    refocus: bool,
    /// Whether the running agent has said anything yet.
    heard: bool,
    /// What to ask Claude Code for, less what its version turned out not
    /// to know.
    extras: claude::Extras,
    status: Status,
    /// Folded parts the person opened (thinking, commands, output, long
    /// changes), by entry.
    opened: HashSet<usize>,
    files_open: bool,
    documents: Documents,
    /// Counts the times the chat folder's files were listed and found
    /// changed, which may change what a reply links to.
    links_read: usize,
    selection: Selection,
    find_bar: Entity<FindBar>,
    find: Option<ThreadFind>,
    /// Options picked so far for each question still to be answered.
    picks: HashMap<String, Vec<(String, String)>>,
    _reader: Option<Task<()>>,
    _start: Option<Task<()>>,
    _retry: Option<Task<()>>,
    _rewind_retry: Option<Task<()>>,
}

impl EventEmitter<AgentEvent> for AgentView {}

impl Focusable for AgentView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.focus_handle(cx)
    }
}

impl AgentView {
    pub fn new(options: AgentOptions, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let composer = cx.new(|cx| TextInput::multiline(placeholder(options.agent), cx));
        let return_focus = composer.focus_handle(cx);
        let find_bar = cx.new(|cx| FindBar::new(return_focus, true, cx));
        cx.subscribe(&find_bar, Self::on_find_event).detach();
        cx.subscribe_in(&composer, window, |this, _, event: &TextInputEvent, window, cx| {
            match event {
                TextInputEvent::Submit => this.submit(window, cx),
                // Esc closes the list of models first, if it is open.
                TextInputEvent::Cancel if this.model_menu => this.close_model_menu(cx),
                TextInputEvent::Cancel if this.find.is_some() => this.close_find(cx),
                TextInputEvent::Cancel => this.stop(cx),
                // The arrows step through the list of models while it is open.
                TextInputEvent::MoveUp if this.model_menu => this.move_model_highlight(false, cx),
                TextInputEvent::MoveDown if this.model_menu => this.move_model_highlight(true, cx),
                // Typing `@` offers the folder's files, and `/` the
                // commands.
                TextInputEvent::Changed => {
                    this.update_mention(cx);
                    this.update_command(cx);
                }
                _ => {}
            }
        })
        .detach();
        cx.on_app_quit(|this: &mut Self, _| {
            // Asked to stop now, while it can still finish its chat log.
            this.process.take();
            async {}
        })
        .detach();
        let protocol = Protocol::new(
            options.agent,
            &options.cwd,
            options.resume.clone(),
            options.remote.is_none(),
        );
        // The other agent's models are asked for at once; this one's come
        // with it as it starts.
        models::ask(options.remote.as_ref(), &options.cwd, Some(options.agent), cx);
        cx.observe_global::<Catalog>(|_, cx| cx.notify()).detach();
        let list = ListState::new(1, ListAlignment::Bottom, px(800.));
        let scrollbar = ListScrollbar::new(&list);
        let mut this = AgentView {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            agent: options.agent,
            remote: options.remote,
            remote_home: None,
            remote_key: new_message_id(),
            signed_out: false,
            cwd: options.cwd,
            session_id: options.resume.clone(),
            title: options.title,
            usage: None,
            model: None,
            picked: options.model,
            effort: None,
            picked_effort: options.effort,
            model_menu: false,
            more_models: HashSet::new(),
            model_highlight: None,
            model_scroll: ScrollHandle::new(),
            resumed: options.resume.is_some(),
            model_button_hovered: false,
            mentioning: None,
            mention_dismissed: None,
            commands: Protocol::commands(options.agent),
            commanding: None,
            command_dismissed: false,
            command_scroll: ScrollHandle::new(),
            files: Arc::new(Vec::new()),
            file_names: Arc::default(),
            files_listed: None,
            listing_files: false,
            focus_handle: cx.focus_handle(),
            composer,
            list,
            scale: scale::get(),
            scrollbar,
            transcript: Transcript::default(),
            protocol,
            process: None,
            state: State::Starting,
            unsent: Vec::new(),
            unheard: Vec::new(),
            editing: None,
            pending_edit: None,
            refocus: false,
            heard: false,
            extras: claude::Extras::ALL,
            status: Status::Idle,
            opened: HashSet::new(),
            files_open: false,
            documents: HashMap::new(),
            links_read: 0,
            selection: Selection::default(),
            find_bar,
            find: None,
            picks: HashMap::new(),
            _reader: None,
            _start: None,
            _retry: None,
            _rewind_retry: None,
        };
        this.start(options.resume, cx);
        this
    }

    // ---- what the tab and sidebar show ---------------------------------------

    pub fn title(&self) -> String {
        if let Some(title) = self.title.as_deref().filter(|title| !title.trim().is_empty()) {
            return title.to_string();
        }
        // Files mentioned at the start are left out, unless they are all
        // there is.
        let first = self.transcript.entries.iter().find_map(|entry| match entry {
            // What a chat on another machine mentions is on that machine.
            Entry::User(text) if self.remote.is_some() => {
                text.lines().map(str::trim).find(|line| !line.is_empty()).map(str::to_string)
            }
            Entry::User(text) => attachments::title_line(text, &self.cwd),
            _ => None,
        });
        match first {
            Some(line) => truncate(&line, 48),
            None => "New chat".to_string(),
        }
    }

    /// The chat's title, if it has one apart from its first message.
    pub fn chat_title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn cwd(&self) -> PathBuf {
        self.cwd.clone()
    }

    /// The machine the agent runs on, when it is not this one.
    pub fn remote(&self) -> Option<&SshTarget> {
        self.remote.as_ref()
    }

    /// The command that signs the agent in, on the machine it runs on.
    pub fn sign_in_command(&self) -> &'static str {
        match (self.agent, &self.remote) {
            (Agent::Claude, _) => "claude auth login",
            // There is no browser on the other machine to come back from:
            // it gives a code to enter in the one here.
            (Agent::Codex, Some(_)) => "codex login --device-auth",
            (Agent::Codex, None) => "codex login",
        }
    }

    /// The sign-in started from this chat is over: the agent is started
    /// again to pick it up, unless it is in the middle of something.
    pub fn signed_in(&mut self, cx: &mut Context<Self>) {
        if self.transcript.working && self.process.is_some() {
            return;
        }
        // Its models could not be had while it was signed out.
        models::ask_again(self.remote.as_ref(), cx);
        self.restart(cx);
    }

    /// The machine the agent runs on, by name.
    fn machine(&self) -> Option<&str> {
        self.remote.as_ref().map(SshTarget::destination)
    }

    /// The chat's folder as it is shown: on another machine, from the home
    /// folder there.
    fn shown_folder(&self) -> String {
        match &self.remote {
            Some(_) if self.cwd.as_os_str().is_empty() => "~".to_string(),
            Some(_) => remote::display_dir(&self.cwd, self.remote_home.as_deref()),
            None => crate::home::display_path(&self.cwd),
        }
    }

    /// The model picked for the chat, to start it on again next time.
    pub fn picked_model(&self) -> Option<&str> {
        self.picked.as_deref()
    }

    /// The level of thinking picked for the chat, to start it with again
    /// next time.
    pub fn picked_effort(&self) -> Option<&str> {
        self.picked_effort.as_deref()
    }

    pub fn status(&self) -> Status {
        self.status
    }

    /// Recomputes the activity indicator. `in_view` is true while the person
    /// is looking at this chat. Returns true when the status changed.
    pub fn update_status(&mut self, in_view: bool) -> bool {
        let working = self.transcript.working;
        let status = if self.transcript.waiting_on_answer() {
            if in_view {
                Status::Working
            } else {
                Status::Attention
            }
        } else if working {
            Status::Working
        } else if self.status == Status::Working && !in_view {
            Status::Done
        } else if in_view {
            Status::Idle
        } else {
            self.status
        };
        let changed = status != self.status;
        self.status = status;
        changed
    }

    // ---- running the agent -----------------------------------------------------

    fn start(&mut self, resume: Option<String>, cx: &mut Context<Self>) {
        self.state = State::Starting;
        self.signed_out = false;
        let agent = self.agent;
        let remote = self.remote.clone().map(|machine| (machine, self.remote_key.clone()));
        let cwd = self.cwd.clone();
        // History is shown only on the first start; a restart carries on.
        let wants_history = self.transcript.entries.is_empty();
        let extras = self.extras;
        let started = cx.background_executor().spawn(async move {
            let remote = remote.as_ref().map(|(machine, key)| (machine, key.as_str()));
            prepare(agent, remote, &cwd, resume.as_deref(), wants_history, extras)
        });
        self._start = Some(cx.spawn(async move |this, cx| {
            let started = started.await;
            let _ = this.update(cx, |this, cx| this.started(started, cx));
        }));
        cx.notify();
    }

    fn started(&mut self, started: Started, cx: &mut Context<Self>) {
        let Start {
            process,
            mut receiver,
            history,
            arrival,
        } = match started {
            Ok(started) => started,
            Err(message) => {
                self.state = State::Exited(Some(message));
                // It will not say which models it has: ask, so the list can
                // tell they cannot be had.
                models::ask(self.remote.as_ref(), &self.cwd, None, cx);
                self.sync_list(None);
                cx.notify();
                return;
            }
        };
        if let Some((updates, title)) = history {
            if self.title.is_none() {
                self.title = title;
            }
            for update in updates {
                self.apply(update, cx);
            }
            // The history is the past: nothing in it is still going.
            self.transcript.working = false;
            self.signed_out = false;
            if !self.transcript.entries.is_empty() {
                self.list.reset(self.transcript.entries.len() + 1);
                self.take_dirty();
            }
        }
        if let Some(arrival) = arrival {
            self.arrived(arrival);
            // The machine could be reached this time: an agent there that
            // could not say its models while it could not is asked again.
            models::ask_again(self.remote.as_ref(), cx);
            models::ask(self.remote.as_ref(), &self.cwd, Some(self.agent), cx);
        }
        for line in self.protocol.start(self.picked.as_deref(), self.picked_effort.as_deref()) {
            process.send(line);
        }
        self.heard = false;
        for (text, id) in std::mem::take(&mut self.unsent) {
            for line in self.protocol.send(&text, &id) {
                process.send(line);
            }
            self.unheard.push((text, id));
        }
        self.process = Some(process);
        self.state = State::Running;
        self._reader = Some(cx.spawn(async move |this, cx| {
            while let Some(first) = receiver.next().await {
                let mut batch = vec![first];
                // Take everything already waiting, so a burst draws once.
                while let Ok(more) = receiver.try_recv() {
                    batch.push(more);
                }
                if this.update(cx, |this, cx| this.read(batch, cx)).is_err() {
                    break;
                }
            }
        }));
        self.sync_list(None);
        cx.emit(AgentEvent::TitleChanged);
        cx.notify();
    }

    /// Takes in what the other machine said of where the agent runs.
    fn arrived(&mut self, arrival: remote::Arrival) {
        if arrival.home.is_some() {
            self.remote_home = arrival.home;
        }
        let Some(dir) = arrival.dir else { return };
        if arrival.dir_missing {
            let wanted = self.shown_folder();
            let now = remote::display_dir(&dir, self.remote_home.as_deref());
            let machine = self.machine().unwrap_or_default();
            self.transcript.apply(Update::Notice {
                error: true,
                text: format!("There is no folder {wanted} on {machine}. This chat is in {now}."),
            });
        }
        if dir != self.cwd {
            self.cwd = dir;
            self.protocol.set_cwd(&self.cwd);
        }
    }

    /// Says why the agent stopped, from how it left and the end of what it
    /// wrote on its way out.
    fn exit_message(&self, code: Option<i32>, errors: &str) -> String {
        match self.machine() {
            // `ssh` itself gave up, or was made to: the agent may well
            // have been fine.
            Some(machine) if code.is_none() || code == Some(remote::SSH_FAILED) => {
                truncate(&remote::lost_message(machine, errors), 300)
            }
            _ => exit_message(self.agent, errors),
        }
    }

    fn read(&mut self, batch: Vec<Output>, cx: &mut Context<Self>) {
        for output in batch {
            match output {
                Output::Line(line) => {
                    self.heard = true;
                    self.unheard.clear();
                    let (updates, replies) = self.protocol.read_line(&line);
                    if let Some(process) = &self.process {
                        for reply in replies {
                            process.send(reply);
                        }
                    }
                    for update in updates {
                        self.apply(update, cx);
                    }
                }
                Output::Exited { success, code, errors } => {
                    self.process = None;
                    models::ask(self.remote.as_ref(), &self.cwd, None, cx);
                    if self.agent == Agent::Claude
                        && !self.heard
                        && self.extras.drop_refused(&errors)
                    {
                        // An older Claude Code: start it again without
                        // asking for what it doesn't know.
                        self.unsent.splice(0..0, std::mem::take(&mut self.unheard));
                        self.restart(cx);
                        continue;
                    }
                    let message = (!success).then(|| self.exit_message(code, &errors));
                    self.signed_out = !success && not_signed_in(&errors);
                    if self.transcript.working {
                        self.transcript.apply(Update::TurnEnded(TurnEnd {
                            stopped: true,
                            ..TurnEnd::default()
                        }));
                    }
                    self.state = State::Exited(message);
                    // A changed message waiting on the agent goes back to
                    // the message box, and one still open no longer waits
                    // to hear about the files.
                    if let Some(pending) = self.pending_edit.take() {
                        self.edit_failed(pending, "the agent stopped running".into(), cx);
                    }
                    let submitted = self
                        .editing
                        .as_mut()
                        .filter(|editing| matches!(editing.files, Preview::Waiting))
                        .map(|editing| {
                            editing.files = Preview::Ready(None);
                            std::mem::take(&mut editing.submitted)
                        });
                    if submitted == Some(true) {
                        self.submit_edit(cx);
                    }
                }
            }
        }
        let dirty = self.take_dirty();
        self.sync_list(dirty);
        cx.notify();
    }

    fn apply(&mut self, update: Update, cx: &mut Context<Self>) {
        let turn_ended = matches!(update, Update::TurnEnded(_));
        match &update {
            Update::FilesSince { message, files } => {
                let answered = self.editing.as_mut().filter(|editing| editing.message == *message).map(|editing| {
                    editing.files = Preview::Ready(files.clone());
                    (editing.entry, std::mem::take(&mut editing.submitted))
                });
                if let Some((entry, submitted)) = answered {
                    self.refresh_entry(entry);
                    // It was sent while the answer was on its way.
                    if submitted {
                        self.submit_edit(cx);
                    }
                    cx.notify();
                }
            }
            Update::Rewound(result) => {
                self.rewound(result.clone(), cx);
                return;
            }
            Update::RewindBusy => {
                self.rewind_busy(cx);
                return;
            }
            Update::Session { id, model } => {
                self.session_id = Some(id.clone());
                if model.is_some() {
                    self.model = model.clone();
                }
                cx.emit(AgentEvent::TitleChanged);
            }
            Update::Models(offered) => {
                models::offered(self.remote.as_ref(), self.agent, offered.clone(), cx);
                cx.notify();
            }
            Update::Commands(listed) => {
                self.commands = listed.clone();
                if self.commanding.is_some() {
                    self.update_command(cx);
                }
            }
            // A turn that ends well shows the agent is signed in; one that
            // ends saying it is not is offered the way to sign in.
            Update::TurnEnded(end) => {
                self.signed_out = end.error.as_deref().is_some_and(says_signed_out);
            }
            Update::Notice { error: true, text } if says_signed_out(text) => {
                self.signed_out = true;
            }
            Update::Model(model) => {
                self.model = Some(model.clone());
                cx.notify();
            }
            Update::Effort(effort) => {
                self.effort = Some(effort.clone());
                cx.notify();
            }
            // Only an agent on this machine is offered the tool.
            Update::OpenFile(opening) if self.remote.is_none() => cx.emit(AgentEvent::Show {
                path: opening.path.clone(),
                line: opening.line,
                review: self.transcript.changed(&opening.path),
            }),
            Update::Title(title) => {
                self.title = Some(title.clone());
                cx.emit(AgentEvent::TitleChanged);
            }
            Update::Usage { tokens, window } => {
                // A count from a reply leaves the window as last heard.
                let window = window.or(self.usage.and_then(|(_, window)| window));
                self.usage = Some((*tokens, window));
                cx.notify();
            }
            Update::RetryLater => {
                self._retry = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(RETRY_AFTER).await;
                    let _ = this.update(cx, |this, _| {
                        let lines = this.protocol.retry();
                        if let Some(process) = &this.process {
                            for line in lines {
                                process.send(line);
                            }
                        }
                    });
                }));
            }
            _ => {}
        }
        self.transcript.apply(update);
        // A changed message waits for the turn it stopped to end.
        if turn_ended && self.pending_edit.is_some() {
            self.go_back(cx);
        }
    }

    /// Keep the search and the list in sync, including on history load
    /// and when an earlier message is rewritten.
    fn take_dirty(&mut self) -> Option<usize> {
        let dirty = self.transcript.take_dirty();
        if let (Some(find), Some(from)) = (&mut self.find, dirty) {
            find.changed(from);
        }
        dirty
    }

    /// Tells the list which rows changed: those from `from` on, and always
    /// the last, which shows what the agent is doing.
    fn sync_list(&mut self, from: Option<usize>) {
        let count = self.transcript.entries.len() + 1;
        let old = self.list.item_count();
        let from = from.unwrap_or(count - 1).min(old.saturating_sub(1)).min(count - 1);
        self.list.splice(from..old, count - from);
        self.scrollbar.rows_changed();
    }

    /// Scrolls the person's message above the top of the view, `up`, or the
    /// one below it to the top. Going down from the last goes to the end,
    /// where the view follows the chat again as it grows.
    fn jump_to_prompt(&mut self, up: bool, cx: &mut Context<Self>) {
        let end = ListOffset {
            item_ix: self.list.item_count(),
            offset_in_item: px(0.),
        };
        let following = self.list.logical_scroll_top().item_ix >= end.item_ix;
        if following && !up {
            return;
        }
        if following {
            // Kept to the end, the list names the end as its top; held
            // where it is, it names the row at the top of the view.
            self.list.scroll_by(-self.list.viewport_bounds().size.height);
        }
        let top = self.list.logical_scroll_top();
        let prompts: Vec<usize> = self
            .transcript
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| matches!(entry, Entry::User(_)))
            .map(|(row, _)| row)
            .collect();
        let partway = top.offset_in_item > px(1.);
        match prompt_to_jump_to(&prompts, top.item_ix, partway, up) {
            Some(row) => self.list.scroll_to(ListOffset {
                item_ix: row,
                offset_in_item: px(0.),
            }),
            // Nothing above the end to go to: it stays at the end.
            None if following || !up => self.list.scroll_to(end),
            None => return,
        }
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).text().trim().to_string();
        if let Some(name) = models::command(&text) {
            let name = name.to_string();
            self.composer.update(cx, |composer, cx| composer.clear(cx));
            self.model_command(&name, cx);
            window.focus(&self.composer.focus_handle(cx));
            return;
        }
        if is_new_command(&text) {
            self.composer.update(cx, |composer, cx| composer.clear(cx));
            cx.emit(AgentEvent::StartOver);
            return;
        }
        // The agent's own `/login` needs its terminal, which is opened.
        if text == "/login" {
            self.composer.update(cx, |composer, cx| composer.clear(cx));
            cx.emit(AgentEvent::SignIn);
            return;
        }
        // On another machine there is no folder open for the chat to be
        // in: it starts in the home folder, and is moved from there.
        if let Some(folder) = cd_command(&text).filter(|_| self.remote.is_some()) {
            let folder = folder.to_string();
            self.composer.update(cx, |composer, cx| composer.clear(cx));
            self.change_folder(&folder, cx);
            window.focus(&self.composer.focus_handle(cx));
            return;
        }
        if self.model_menu {
            // Return picks from the open list; a message typed meanwhile is
            // sent instead.
            if text.is_empty() {
                self.choose_highlighted(cx);
                return;
            }
            self.close_model_menu(cx);
        }
        if text.is_empty() {
            return;
        }
        self.composer.update(cx, |composer, cx| composer.clear(cx));
        self.send_message(text, cx);
        window.focus(&self.composer.focus_handle(cx));
    }

    /// Shows a message and sends it, or holds it until the agent runs.
    fn send_message(&mut self, text: String, cx: &mut Context<Self>) {
        let first = !self
            .transcript
            .entries
            .iter()
            .any(|entry| matches!(entry, Entry::User(_)));
        let id = new_message_id();
        let named = self.protocol.names_messages().then(|| id.clone());
        self.transcript.add_user(&text, named);
        self.transcript.apply(Update::TurnStarted);
        match (&self.process, &self.state) {
            (Some(process), _) => {
                for line in self.protocol.send(&text, &id) {
                    process.send(line);
                }
                if !self.heard {
                    self.unheard.push((text, id));
                }
            }
            (None, State::Exited(_)) => {
                self.unsent.push((text, id));
                self.restart(cx);
            }
            (None, _) => self.unsent.push((text, id)),
        }
        // What was just said is shown, wherever the list was scrolled to.
        self.take_dirty();
        self.list.reset(self.transcript.entries.len() + 1);
        self.selection.clear();
        if first {
            cx.emit(AgentEvent::TitleChanged);
        }
        cx.notify();
    }

    // ---- changing an earlier message -------------------------------------

    /// Opens the person's message at `entry` to be changed and sent again
    /// in its place.
    fn start_edit(&mut self, entry: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit(entry) {
            return;
        }
        let (Some(Entry::User(text)), Some(message)) = (
            self.transcript.entries.get(entry),
            self.transcript.user_id(entry).map(str::to_owned),
        ) else {
            return;
        };
        let text = text.clone();
        let input = cx.new(|cx| {
            let mut input = TextInput::multiline("", cx);
            // ⌘Z stops at the message as it was sent.
            input.set_text(&text, cx);
            input
        });
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &TextInputEvent, window, cx| {
            match event {
                TextInputEvent::Submit => {
                    this.submit_edit(cx);
                    this.focus_after_edit(window, cx);
                }
                TextInputEvent::Cancel => this.cancel_edit(window, cx),
                _ => {}
            }
        });
        window.focus(&input.focus_handle(cx));
        let preview = self.protocol.preview_files(&message);
        let files = if preview.is_empty() {
            Preview::Ready(None)
        } else {
            self.send_lines(preview);
            Preview::Waiting
        };
        if let Some(previous) = self.editing.replace(Editing {
            entry,
            message,
            input,
            files,
            asking: false,
            submitted: false,
            _subscription: subscription,
        }) {
            self.refresh_entry(previous.entry);
        }
        self.selection.clear();
        self.refresh_entry(entry);
        cx.notify();
    }

    /// Whether the person's message at `entry` can be changed now: the agent
    /// is running to go back to before it, and is not already going back.
    fn can_edit(&self, entry: usize) -> bool {
        self.process.is_some() && self.pending_edit.is_none() && self.transcript.can_edit(entry)
    }

    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editing) = self.editing.take() {
            self.refresh_entry(editing.entry);
        }
        window.focus(&self.composer.focus_handle(cx));
        cx.notify();
    }

    /// The changed message was sent: asks about the files first if later
    /// turns changed any, and waits for the agent to say if it does not
    /// know yet.
    fn submit_edit(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.as_mut() else {
            return;
        };
        let empty = editing.input.read(cx).text().trim().is_empty();
        if empty || editing.asking {
            return;
        }
        match &editing.files {
            Preview::Waiting => editing.submitted = true,
            Preview::Ready(Some(_)) => {
                editing.asking = true;
                let entry = editing.entry;
                self.refresh_entry(entry);
            }
            Preview::Ready(None) => self.send_edit(false, cx),
        }
        cx.notify();
    }

    /// Once the box is gone, the cursor goes back to the message box.
    fn focus_after_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_none() {
            window.focus(&self.composer.focus_handle(cx));
        }
    }

    /// Sends the changed message in place of the original, putting the
    /// files back first if `revert`: stops the agent if it is working,
    /// then asks it to go back to before the original.
    fn send_edit(&mut self, revert: bool, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.take() else {
            return;
        };
        let text = editing.input.read(cx).text().trim().to_string();
        if text.is_empty() {
            self.editing = Some(editing);
            return;
        }
        self.refresh_entry(editing.entry);
        self.pending_edit = Some(PendingEdit {
            entry: editing.entry,
            message: editing.message,
            text,
            revert,
            asked: false,
            busy: 0,
        });
        self.refocus = true;
        if self.transcript.working {
            self.stop(cx);
        } else {
            self.go_back(cx);
        }
        cx.notify();
    }

    /// Asks the agent to go back to before the message being replaced.
    fn go_back(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_edit.as_mut().filter(|pending| !pending.asked) else {
            return;
        };
        let Some(process) = &self.process else {
            let pending = self.pending_edit.take().expect("checked above");
            self.edit_failed(pending, "the agent isn't running".into(), cx);
            return;
        };
        pending.asked = true;
        let last_seen = self.transcript.last_user_id().map(str::to_owned);
        for line in self.protocol.rewind(&pending.message, last_seen.as_deref(), pending.revert) {
            process.send(line);
        }
    }

    /// The agent would not go back while a turn runs, as one it started by
    /// itself: the turn is stopped, and the agent asked again once it ends,
    /// or in a moment if its end goes unheard.
    fn rewind_busy(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_edit.as_mut() else {
            return;
        };
        pending.busy += 1;
        if pending.busy > REWIND_TRIES {
            let pending = self.pending_edit.take().expect("checked above");
            self.edit_failed(pending, format!("{} kept working after being stopped", self.agent.label()), cx);
            return;
        }
        pending.asked = false;
        let interrupt = self.protocol.interrupt();
        self.send_lines(interrupt);
        self._rewind_retry = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REWIND_RETRY_AFTER).await;
            let _ = this.update(cx, |this, cx| this.go_back(cx));
        }));
    }

    /// The agent answered about going back: the chat is cut there and the
    /// changed message sent, or the person is told why not.
    fn rewound(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_edit.take() else {
            return;
        };
        self._rewind_retry = None;
        match result {
            Ok(()) => {
                self.cut(pending.entry);
                self.send_message(pending.text, cx);
            }
            Err(why) => self.edit_failed(pending, why, cx),
        }
    }

    /// Says why a changed message was not sent, and keeps its text in the
    /// message box so it is not lost.
    fn edit_failed(&mut self, pending: PendingEdit, why: String, cx: &mut Context<Self>) {
        self._rewind_retry = None;
        self.transcript.apply(Update::Notice {
            error: true,
            text: format!("Couldn't go back to that message: {why}. Your changed message is in the box below."),
        });
        if self.composer.read(cx).text().trim().is_empty() {
            self.composer.update(cx, |composer, cx| composer.insert(&pending.text, cx));
        }
        self.refresh_entry(pending.entry);
        let dirty = self.take_dirty();
        self.sync_list(dirty);
        cx.notify();
    }

    /// Drops the entry at `entry` and everything after it.
    fn cut(&mut self, entry: usize) {
        self.transcript.cut(entry);
        self.take_dirty();
        self.opened.retain(|at| *at < entry);
        self.documents.retain(|at, _| *at < entry);
        self.picks.clear();
        self.selection.clear();
        self.list.reset(self.transcript.entries.len() + 1);
    }

    /// Draws an entry again, as at a different height.
    fn refresh_entry(&mut self, entry: usize) {
        if entry < self.list.item_count() {
            self.list.splice(entry..entry + 1, 1);
            self.scrollbar.rows_changed();
        }
    }

    fn send_lines(&self, lines: Vec<String>) {
        if let Some(process) = &self.process {
            for line in lines {
                process.send(line);
            }
        }
    }

    /// Starts the agent again, carrying on with the same chat.
    fn restart(&mut self, cx: &mut Context<Self>) {
        let resume = self.session_id.clone();
        self.protocol = Protocol::new(self.agent, &self.cwd, resume.clone(), self.remote.is_none());
        // What has been said is shown already.
        if !self.transcript.entries.is_empty() {
            self.protocol.skip_history();
        }
        self.start(resume, cx);
    }

    /// Adds a line of Nexus's own to the conversation.
    fn note(&mut self, error: bool, text: String, cx: &mut Context<Self>) {
        self.transcript.apply(Update::Notice { error, text });
        let dirty = self.take_dirty();
        self.sync_list(dirty);
        cx.notify();
    }

    /// `/cd` typed in a chat on another machine, with what followed it:
    /// the chat is run in that folder there instead. Only a chat that has
    /// not begun can move: an agent keeps a conversation with the folder
    /// it was had in.
    fn change_folder(&mut self, folder: &str, cx: &mut Context<Self>) {
        let machine = self.machine().unwrap_or_default().to_string();
        if folder.is_empty() {
            let text = format!(
                "This chat is in {} on {machine}. `/cd` and a folder moves a chat that has not begun.",
                self.shown_folder()
            );
            return self.note(false, text, cx);
        }
        if self.begun() {
            let text = "A chat stays in the folder it began in. Start a new chat, \
                        then `/cd` before its first message."
                .to_string();
            return self.note(true, text, cx);
        }
        // Dropping the running agent stops it.
        self.process = None;
        self._reader = None;
        self._start = None;
        self._retry = None;
        self._rewind_retry = None;
        self.session_id = None;
        self.usage = None;
        self.heard = false;
        self.unheard.clear();
        self.cwd = remote::folder_named(folder, &self.cwd);
        self.protocol = Protocol::new(self.agent, &self.cwd, None, self.remote.is_none());
        self.start(None, cx);
        cx.emit(AgentEvent::TitleChanged);
    }

    // ---- the model --------------------------------------------------------------

    /// The model the chat runs on, among those its agent offers.
    fn current_model<'a>(&self, cx: &'a App) -> Option<&'a Model> {
        let running = self.model.as_deref().or(self.picked.as_deref())?;
        let catalog = cx.try_global::<Catalog>()?;
        transcript::model_named(catalog.on(self.remote.as_ref()).models(self.agent), running)
    }

    /// How hard the model the chat runs on thinks: the level the agent
    /// last named, if the model has it, otherwise the model's own default.
    fn current_effort(&self, cx: &App) -> Option<String> {
        let model = self.current_model(cx);
        let offered = |effort: &str| model.is_none_or(|model| model.efforts.iter().any(|level| level == effort));
        self.effort
            .clone()
            .filter(|effort| offered(effort))
            .or_else(|| model.and_then(|model| model.default_effort.clone()))
    }

    /// The level picked for the chat, if `model` has it: what carries over
    /// to that model.
    fn effort_for(&self, model: &Model) -> Option<String> {
        self.picked_effort
            .clone()
            .filter(|effort| model.efforts.iter().any(|level| level == effort))
    }

    /// Has the model think at `effort` from the next reply on, and on every
    /// start after. The list of models stays open.
    fn pick_effort(&mut self, effort: String, cx: &mut Context<Self>) {
        self.picked_effort = Some(effort.clone());
        // Shown at once; Claude Code says soon after what it took.
        self.effort = Some(effort.clone());
        if self.state == State::Running {
            let lines = self.protocol.set_effort(Some(&effort));
            self.send_lines(lines);
        }
        // New chats start on it from now on, with this model.
        if let Some(model) = self.current_model(cx).map(|model| model.id.clone()) {
            models::remember(self.agent, &model, Some(&effort), cx);
        }
        cx.notify();
    }

    /// Whether anything has been said in the chat, or it carries on an
    /// earlier one: then it can no longer move to the other agent.
    fn begun(&self) -> bool {
        self.resumed
            || !self.unsent.is_empty()
            || self
                .transcript
                .entries
                .iter()
                .any(|entry| matches!(entry, Entry::User(_)))
    }

    /// Runs the chat on `model` of `agent` from the next reply on, and on
    /// every start after. A model of the other agent takes over a chat
    /// that has not begun; one that has carries on where it is, and the
    /// model gets a new chat of its own beside it.
    fn pick_model(&mut self, agent: Agent, model: Model, cx: &mut Context<Self>) {
        self.model_menu = false;
        self.refocus = true;
        // The level of thinking picked carries over where the model has it.
        let effort = self.effort_for(&model);
        // New chats start on it from now on.
        models::remember(agent, &model.id, effort.as_deref(), cx);
        if agent != self.agent {
            if self.begun() {
                cx.emit(AgentEvent::NewChat {
                    agent,
                    model: model.id,
                });
            } else {
                self.swap_agent(agent, model, cx);
            }
            cx.notify();
            return;
        }
        let changed = self.current_model(cx).is_none_or(|current| current.id != model.id);
        let dropped = self.picked_effort.is_some() && effort.is_none();
        self.picked = Some(model.id.clone());
        self.picked_effort = effort.clone();
        // Shown at once; the agent says soon after what it runs.
        self.model = Some(model.resolved.clone());
        if effort.is_some() {
            self.effort = effort.clone();
        }
        // Not yet running: the pick is sent when it starts. The level of
        // thinking goes again with the model, or back to the model's own
        // if it does not have the one picked.
        if self.state == State::Running {
            let mut lines = self.protocol.set_model(&model.id);
            if effort.is_some() || dropped {
                lines.extend(self.protocol.set_effort(effort.as_deref()));
            }
            self.send_lines(lines);
        }
        // Where the conversation changed hands is kept in it.
        if changed && self.begun() {
            self.transcript.apply(Update::Notice {
                error: false,
                text: format!("Switched to {}", model.name),
            });
            let dirty = self.take_dirty();
            self.sync_list(dirty);
        }
        cx.notify();
    }

    /// Runs this chat, which has not begun, on `model` of `agent` instead
    /// of the agent it has: that one is stopped, and `agent` started in its
    /// place.
    fn swap_agent(&mut self, agent: Agent, model: Model, cx: &mut Context<Self>) {
        // Dropping the running agent stops it.
        self.process = None;
        self._reader = None;
        self._start = None;
        self._retry = None;
        self._rewind_retry = None;
        self.agent = agent;
        self.session_id = None;
        self.usage = None;
        self.picked_effort = self.effort_for(&model);
        self.effort = None;
        self.picked = Some(model.id.clone());
        self.model = Some(model.resolved);
        self.heard = false;
        self.unheard.clear();
        self.extras = claude::Extras::ALL;
        // Nothing has been said; anything shown was about the other agent.
        self.transcript = Transcript::default();
        if let Some(find) = &mut self.find {
            find.changed(0);
        }
        self.documents.clear();
        self.opened.clear();
        self.selection.clear();
        self.list.reset(1);
        self.scrollbar.rows_changed();
        self.protocol = Protocol::new(agent, &self.cwd, None, self.remote.is_none());
        self.commands = Protocol::commands(agent);
        self.commanding = None;
        self.composer
            .update(cx, |composer, cx| composer.set_placeholder(placeholder(agent), cx));
        self.start(None, cx);
        cx.emit(AgentEvent::TitleChanged);
    }

    /// `/model` typed in the message box, with what followed it: the list
    /// of models for nothing, otherwise the model it names.
    fn model_command(&mut self, name: &str, cx: &mut Context<Self>) {
        if name.is_empty() {
            self.open_model_menu(cx);
            return;
        }
        let found = cx
            .try_global::<Catalog>()
            .and_then(|catalog| catalog.on(self.remote.as_ref()).find(name))
            .map(|(agent, model)| (agent, model.clone()));
        match found {
            Some((agent, model)) => self.pick_model(agent, model, cx),
            None => {
                self.transcript.apply(Update::Notice {
                    error: true,
                    text: format!("No model is called \u{201c}{name}\u{201d}. Pick one from the list."),
                });
                let dirty = self.take_dirty();
                self.sync_list(dirty);
                self.open_model_menu(cx);
            }
        }
    }

    /// The rows of the list of models: each agent's name, then its models,
    /// newer ones first, then its older ones if they are shown.
    fn menu_rows(&self, cx: &App) -> Vec<MenuRow> {
        let catalog = cx
            .try_global::<Catalog>()
            .map(|catalog| catalog.on(self.remote.as_ref()));
        let mut rows = Vec::new();
        for agent in AGENTS {
            rows.push(MenuRow::Heading(agent));
            let offered = catalog.map_or(&[][..], |catalog| catalog.models(agent));
            rows.extend(
                offered
                    .iter()
                    .filter(|model| !model.more)
                    .map(|model| MenuRow::Model(agent, model.clone())),
            );
            if offered.iter().any(|model| model.more) {
                rows.push(MenuRow::More(agent));
                if self.more_models.contains(&agent) {
                    rows.extend(
                        offered
                            .iter()
                            .filter(|model| model.more)
                            .map(|model| MenuRow::Model(agent, model.clone())),
                    );
                }
            }
        }
        rows
    }

    fn open_model_menu(&mut self, cx: &mut Context<Self>) {
        self.model_menu = true;
        // Older models are shown at once if one of them runs now, and the
        // arrows start from the model that runs.
        let current = self.current_model(cx).cloned();
        if current.as_ref().is_some_and(|model| model.more) {
            self.more_models.insert(self.agent);
        }
        let rows = self.menu_rows(cx);
        let row = current
            .map(|model| MenuRow::Model(self.agent, model))
            .filter(|row| rows.contains(row))
            .or_else(|| rows.iter().find(|row| matches!(row, MenuRow::Model(..))).cloned());
        self.highlight_model_row(row, &rows);
        cx.notify();
    }

    fn toggle_model_menu(&mut self, cx: &mut Context<Self>) {
        if self.model_menu {
            self.close_model_menu(cx);
        } else {
            self.open_model_menu(cx);
        }
    }

    fn close_model_menu(&mut self, cx: &mut Context<Self>) {
        if self.model_menu {
            self.model_menu = false;
            self.refocus = true;
            cx.notify();
        }
    }

    /// Marks `row` as the one Return picks, scrolled into view.
    fn highlight_model_row(&mut self, row: Option<MenuRow>, rows: &[MenuRow]) {
        if let Some(index) = row.as_ref().and_then(|row| rows.iter().position(|other| other == row)) {
            self.model_scroll.scroll_to_item(index);
        }
        self.model_highlight = row;
    }

    /// Moves the row Return picks to the next one down, or up, that can be
    /// picked.
    fn move_model_highlight(&mut self, down: bool, cx: &mut Context<Self>) {
        let rows = self.menu_rows(cx);
        let choosable: Vec<usize> = (0..rows.len())
            .filter(|&index| !matches!(rows[index], MenuRow::Heading(_)))
            .collect();
        let at = self
            .model_highlight
            .as_ref()
            .and_then(|row| choosable.iter().position(|&index| rows[index] == *row));
        let next = match (at, down) {
            (None, true) => choosable.first(),
            (None, false) => choosable.last(),
            (Some(at), true) => choosable.get(at + 1).or(choosable.last()),
            (Some(at), false) => choosable.get(at.saturating_sub(1)),
        };
        let row = next.map(|&index| rows[index].clone());
        self.highlight_model_row(row, &rows);
        cx.notify();
    }

    /// Return in the open list: picks the row the arrows are on.
    fn choose_highlighted(&mut self, cx: &mut Context<Self>) {
        match self.model_highlight.clone() {
            Some(MenuRow::Model(agent, model)) => self.pick_model(agent, model, cx),
            Some(MenuRow::More(agent)) => self.toggle_more_models(agent, cx),
            Some(MenuRow::Heading(_)) | None => {}
        }
    }

    fn toggle_more_models(&mut self, agent: Agent, cx: &mut Context<Self>) {
        if !self.more_models.remove(&agent) {
            self.more_models.insert(agent);
        }
        cx.notify();
    }

    /// Stops what the agent is doing, keeping the chat open.
    fn stop(&mut self, cx: &mut Context<Self>) {
        if !self.transcript.working {
            return;
        }
        if let Some(process) = &self.process {
            for line in self.protocol.interrupt() {
                process.send(line);
            }
        }
        cx.notify();
    }

    fn answer(&mut self, request: String, answer: Answer, label: String, cx: &mut Context<Self>) {
        let picks = self.picks.remove(&request).unwrap_or_default();
        let lines = self.protocol.answer(&request, answer, &picks);
        if let Some(process) = &self.process {
            for line in lines {
                process.send(line);
            }
        }
        self.transcript.apply(Update::Answered { request, label });
        let dirty = self.take_dirty();
        self.sync_list(dirty);
        cx.notify();
    }

    fn pick(&mut self, request: String, question: String, option: String, multiple: bool, cx: &mut Context<Self>) {
        let picks = self.picks.entry(request).or_default();
        let existing = picks
            .iter()
            .position(|(asked, _)| *asked == question);
        match (existing, multiple) {
            (Some(index), true) => {
                let chosen: Vec<&str> = picks[index].1.split(", ").collect();
                let mut chosen: Vec<String> = chosen.into_iter().map(str::to_owned).collect();
                match chosen.iter().position(|label| *label == option) {
                    Some(at) => {
                        chosen.remove(at);
                    }
                    None => chosen.push(option),
                }
                if chosen.is_empty() {
                    picks.remove(index);
                } else {
                    picks[index].1 = chosen.join(", ");
                }
            }
            (Some(index), false) => picks[index].1 = option,
            (None, _) => picks.push((question, option)),
        }
        self.list.splice(0..self.list.item_count(), self.transcript.entries.len() + 1);
        self.scrollbar.rows_changed();
        cx.notify();
    }

    /// At a new scale every row is a new height: measures them again,
    /// keeping the place read to, or the end when the view follows it.
    fn rescale(&mut self) {
        let ratio = scale::get() / self.scale;
        self.scale = scale::get();
        let top = self.list.logical_scroll_top();
        let count = self.list.item_count();
        self.list.reset(count);
        if top.item_ix < count {
            self.list.scroll_to(ListOffset {
                offset_in_item: top.offset_in_item * ratio,
                ..top
            });
        }
        self.scrollbar.rows_changed();
    }

    fn toggle(&mut self, entry: usize, cx: &mut Context<Self>) {
        if !self.opened.remove(&entry) {
            self.opened.insert(entry);
        }
        if entry < self.transcript.entries.len() {
            self.list.splice(entry..entry + 1, 1);
            self.scrollbar.rows_changed();
        }
        cx.notify();
    }

    fn is_open(&self, entry: usize) -> bool {
        self.opened.contains(&entry)
    }

    fn open_path(&mut self, path: PathBuf, line: Option<u32>, cx: &mut Context<Self>) {
        // A file on another machine cannot be shown from here.
        if self.remote.is_some() {
            return;
        }
        // A file the chat changed is shown with its changes marked.
        if self.transcript.changed(&path) {
            cx.emit(AgentEvent::Review { path, line });
            return;
        }
        let is_dir = path.is_dir();
        cx.emit(AgentEvent::Open(LinkTarget::File {
            path,
            line,
            column: None,
            is_dir,
        }));
    }

    fn follow_link(&mut self, address: &str, cx: &mut Context<Self>) {
        match markdown::target(address, &self.cwd) {
            // What a chat on another machine says comes from that machine:
            // its links open pages, and nothing else an address can start.
            markdown::Target::Url(url) if self.remote.is_some() && !is_web_address(&url) => {}
            markdown::Target::Url(url) => cx.open_url(&url),
            markdown::Target::File(path) => self.open_path(path, markdown::line_of(address), cx),
            _ => {}
        }
    }

    // ---- find -------------------------------------------------------------

    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model_menu = false;
        self.refocus = false;
        let seed = self.selected_text().filter(|s| !s.trim().is_empty() && !s.contains('\n'));
        self.find_bar.update(cx, |bar, cx| {
            if let Some(seed) = seed {
                bar.set_query(&seed, cx);
            }
            bar.focus(window, cx);
        });
        self.find.get_or_insert_with(ThreadFind::default);
        self.set_find_query(cx);
    }

    fn on_find_event(&mut self, _: Entity<FindBar>, event: &FindEvent, cx: &mut Context<Self>) {
        match event {
            FindEvent::Changed => self.set_find_query(cx),
            FindEvent::Next => self.find_step(true, cx),
            FindEvent::Previous => self.find_step(false, cx),
            FindEvent::Dismissed => self.close_find(cx),
            FindEvent::Replace | FindEvent::ReplaceAll => {}
        }
    }

    fn close_find(&mut self, cx: &mut Context<Self>) {
        self.find = None;
        cx.notify();
    }

    fn set_find_query(&mut self, cx: &mut Context<Self>) {
        if let Some(find) = &mut self.find {
            find.set_query(self.find_bar.read(cx).matcher(cx));
            cx.notify();
        }
    }

    pub fn find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.sync_find(Some(forward), cx);
    }

    fn sync_find(&mut self, step: Option<bool>, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        let folder = self.remote.is_none().then_some(self.cwd.as_path());
        let editing = self.editing.as_ref().map(|edit| edit.entry);
        let changed = find.sync(&self.transcript.entries, &self.documents, folder, editing);
        if let Some(forward) = step {
            find.step(forward);
            cx.notify();
        }
        if changed || step.is_some() {
            let found = find.found();
            self.find_bar.update(cx, |bar, cx| {
                bar.set_results(found.current, found.matches.len(), cx);
            });
        }
    }

    fn found(&self) -> Found<'_> {
        self.find.as_ref().map(ThreadFind::found).unwrap_or_default()
    }

    // ---- selecting and copying ---------------------------------------------

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if crate::platform::context_click(event) {
            if let Some(link) = self.selection.link_at(event.position).and_then(|address| {
                links::MenuLink::markdown(&address, &self.cwd, self.remote.is_some())
            }) {
                window.prevent_default();
                cx.stop_propagation();
                cx.emit(AgentEvent::LinkMenu(event.position, link));
            }
            return;
        }
        self.selection
            .press(event.position, event.click_count, event.modifiers.shift);
        if self.selection.range().is_some() {
            window.focus(&self.focus_handle);
        } else {
            // With nothing selected to copy, a click leaves the cursor in the
            // message box, so what is typed next goes to the agent.
            window.focus(&self.composer.focus_handle(cx));
        }
        // Keeps the transcript, and the pane round it, from taking focus
        // themselves.
        window.prevent_default();
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selection.is_dragging() {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.selection.release(event.position);
            cx.notify();
            return;
        }
        if self.selection.drag(event.position) {
            if self.selection.range().is_some() && !self.focus_handle.is_focused(window) {
                window.focus(&self.focus_handle);
            }
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selection.is_dragging() {
            return;
        }
        if let Some(address) = self.selection.release(event.position) {
            self.follow_link(&address, cx);
        }
        cx.notify();
    }

    /// The text selected in the conversation, as it would be typed.
    fn selected_text(&self) -> Option<String> {
        let selected = self.selection.range()?;
        let first = selected.start.row / ROWS_PER_ENTRY;
        let last = (selected.end.row / ROWS_PER_ENTRY).min(self.transcript.entries.len().saturating_sub(1));
        let mut parts = Vec::new();
        for index in first..=last {
            let base = index * ROWS_PER_ENTRY;
            let within = |place: Place, fallback: Place| {
                if place.row / ROWS_PER_ENTRY == index {
                    Place {
                        row: place.row - base,
                        ..place
                    }
                } else {
                    fallback
                }
            };
            let local = within(selected.start, Place::default())..within(selected.end, Place::END);
            let text = match &self.transcript.entries[index] {
                Entry::User(text) | Entry::Notice { text, .. }
                | Entry::TurnEnd(TurnEnd { error: Some(text), .. }) => {
                    selection::part(&selected, base, 0, text).map(|part| text[part.range].to_string())
                }
                Entry::Text(_) | Entry::Tool(Tool { kind: ToolKind::Plan, .. }) => self
                    .documents
                    .get(&index)
                    .map(|(.., document)| document.text_between(&local)),
                _ => None,
            };
            if let Some(text) = text.filter(|text| !text.is_empty()) {
                parts.push(text);
            }
        }
        Some(parts.join("\n\n")).filter(|text| !text.is_empty())
    }

    fn copy(&mut self, _: &CopySelection, _: &mut Window, cx: &mut Context<Self>) {
        match self.selected_text() {
            Some(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            None => self.copy_nothing(cx),
        }
    }

    /// Off macOS, `Ctrl-C` with nothing selected to copy stops the agent,
    /// as it would in a terminal.
    fn copy_nothing(&mut self, cx: &mut Context<Self>) {
        if !cfg!(target_os = "macos") {
            self.stop(cx);
        }
    }

    // ---- dropping files ------------------------------------------------------

    /// Puts the `@` mention of each file or picture dropped on the page in
    /// the message being written, where its cursor is, as if typed: in an
    /// earlier message being changed, if one is open, or else the next.
    fn drop_paths(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        // The agent reads what is mentioned from its own machine's disk.
        if let Some(machine) = self.machine() {
            let text = format!("A file on this machine can't be mentioned in a chat on {machine}.");
            return self.note(true, text, cx);
        }
        let mentions = paths
            .iter()
            .map(|path| attachments::mention(path, &self.cwd))
            .collect::<Vec<_>>()
            .join(" ");
        let input = match &self.editing {
            Some(editing) => editing.input.clone(),
            None => self.composer.clone(),
        };
        input.update(cx, |input, cx| insert_words(input, &mentions, cx));
        window.focus(&input.focus_handle(cx));
        cx.notify();
    }

    /// Puts what ⌘L took from a file or a terminal in the message box at the
    /// cursor, ready to be asked about: code on lines of its own, a file
    /// as a mention.
    pub fn add_quote(&mut self, quote: &Quote, window: &mut Window, cx: &mut Context<Self>) {
        if quote.text.is_none() {
            if let Some(machine) = self.machine() {
                let text = format!("A file on this machine can't be mentioned in a chat on {machine}.");
                return self.note(true, text, cx);
            }
        }
        let written = quote.written(&self.cwd);
        if written.is_empty() {
            return;
        }
        self.composer.update(cx, |composer, cx| {
            if quote.text.is_none() {
                return insert_words(composer, &written, cx);
            }
            let cursor = composer.cursor();
            let before = &composer.text()[..cursor];
            let gap = if before.is_empty() || before.ends_with('\n') { "" } else { "\n" };
            composer.replace_range(cursor..cursor, &format!("{gap}{written}\n"), cx);
        });
        window.focus(&self.composer.focus_handle(cx));
        cx.notify();
    }

    // ---- `@` mentions -------------------------------------------------------

    /// Opens, narrows or closes the list of files as an `@` mention is
    /// typed. A chat on another machine has no files here to offer.
    fn update_mention(&mut self, cx: &mut Context<Self>) {
        let (range, query) = {
            let composer = self.composer.read(cx);
            let range = attachments::mention_at(composer.text(), composer.cursor())
                .filter(|_| self.remote.is_none());
            let query = range
                .as_ref()
                .map(|range| composer.text()[range.start + 1..range.end].to_string());
            (range, query)
        };
        let (Some(range), Some(query)) = (range, query) else {
            self.mention_dismissed = None;
            if self.mentioning.take().is_some() {
                cx.notify();
            }
            return;
        };
        if self.mention_dismissed == Some(range.start) {
            return;
        }
        self.mention_dismissed = None;
        if self.files_listed.is_none_or(|at| at.elapsed() > FILES_LIFETIME) {
            self.list_files(cx);
        }
        self.close_model_menu(cx);
        let hits = file_search::name_matches(&self.files, &query, MENTION_HITS);
        let highlight = match &self.mentioning {
            Some(mentioning) if mentioning.hits == hits => mentioning.highlight,
            _ => 0,
        };
        self.mentioning = Some(Mentioning {
            range,
            hits,
            highlight,
        });
        cx.notify();
    }

    /// Lists the chat folder's files, off the UI thread, for `@` to offer.
    fn list_files(&mut self, cx: &mut Context<Self>) {
        if self.listing_files {
            return;
        }
        self.listing_files = true;
        let root = self.cwd.clone();
        cx.spawn(async move |this, cx| {
            let (files, names) = cx
                .background_spawn(async move {
                    let files = file_search::list_files(&root);
                    let names = file_search::Names::new(&files);
                    (files, names)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.listing_files = false;
                this.files_listed = Some(Instant::now());
                // Replies are linked again, as a file they name may now be
                // found, or be gone.
                if *this.files != files {
                    this.links_read += 1;
                    cx.notify();
                }
                this.files = Arc::new(files);
                this.file_names = Arc::new(names);
                if this.mentioning.is_some() {
                    this.update_mention(cx);
                }
            });
        })
        .detach();
    }

    /// The list of files for an `@` mention, while the mention is still
    /// where the cursor is.
    fn mention_menu(&self, cx: &App) -> Option<&Mentioning> {
        let mentioning = self.mentioning.as_ref()?;
        let composer = self.composer.read(cx);
        let here = attachments::mention_at(composer.text(), composer.cursor());
        (here.as_ref() == Some(&mentioning.range)).then_some(mentioning)
    }

    fn move_mention_highlight(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(mentioning) = self.mentioning.as_mut() else {
            return;
        };
        let count = mentioning.hits.len();
        if count == 0 {
            return;
        }
        mentioning.highlight = if down {
            (mentioning.highlight + 1) % count
        } else {
            (mentioning.highlight + count - 1) % count
        };
        cx.notify();
    }

    /// Puts the mention of the file at `index` in the list in place of what
    /// was typed for it.
    fn pick_mention(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mentioning) = self.mentioning.take() else {
            return;
        };
        let Some(file) = mentioning.hits.get(index).and_then(|&hit| self.files.get(hit)) else {
            return;
        };
        let written = format!("{} ", attachments::mention(&file.path, &self.cwd));
        self.composer
            .update(cx, |composer, cx| composer.replace_range(mentioning.range, &written, cx));
        window.focus(&self.composer.focus_handle(cx));
        cx.notify();
    }

    /// Esc closes the list; it stays closed while the same mention is typed.
    fn dismiss_mention(&mut self, cx: &mut Context<Self>) {
        if let Some(mentioning) = self.mentioning.take() {
            self.mention_dismissed = Some(mentioning.range.start);
            cx.notify();
        }
    }

    // ---- `/` commands -------------------------------------------------------

    /// Opens, narrows or closes the list of commands as one is typed at the
    /// start of the message box.
    fn update_command(&mut self, cx: &mut Context<Self>) {
        let typed = {
            let composer = self.composer.read(cx);
            commands::typed(composer.text(), composer.cursor())
                .map(|range| (range.clone(), composer.text()[range.start + 1..range.end].to_string()))
        };
        let Some((range, query)) = typed else {
            self.command_dismissed = false;
            if self.commanding.take().is_some() {
                cx.notify();
            }
            return;
        };
        if self.command_dismissed {
            return;
        }
        self.close_model_menu(cx);
        let offered = commands::offered(&self.commands, self.agent, self.machine());
        let hits: Vec<Command> = commands::matching(&offered, &query)
            .into_iter()
            .map(|index| offered[index].clone())
            .collect();
        // The one chosen stays chosen while it is still found.
        let highlight = self
            .commanding
            .as_ref()
            .and_then(|commanding| commanding.hits.get(commanding.highlight))
            .and_then(|chosen| hits.iter().position(|command| command.name == chosen.name))
            .unwrap_or(0);
        self.command_scroll.scroll_to_item(highlight);
        self.commanding = Some(Commanding {
            range,
            hits,
            highlight,
        });
        cx.notify();
    }

    /// The list of commands, while the command is still where the cursor
    /// is.
    fn command_menu(&self, cx: &App) -> Option<&Commanding> {
        let commanding = self.commanding.as_ref()?;
        let composer = self.composer.read(cx);
        let here = commands::typed(composer.text(), composer.cursor());
        (here.as_ref() == Some(&commanding.range)).then_some(commanding)
    }

    fn move_command_highlight(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(commanding) = self.commanding.as_mut() else {
            return;
        };
        let count = commanding.hits.len();
        if count == 0 {
            return;
        }
        commanding.highlight = if down {
            (commanding.highlight + 1) % count
        } else {
            (commanding.highlight + count - 1) % count
        };
        self.command_scroll.scroll_to_item(commanding.highlight);
        cx.notify();
    }

    /// Puts the command at `index` in the list in place of what was typed
    /// for it, and with `run`, runs it, with anything already typed after
    /// it, unless it needs something typed after it first. Otherwise it
    /// waits, followed by a space, for what is typed after it.
    fn pick_command(&mut self, index: usize, run: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(commanding) = self.commanding.take() else {
            return;
        };
        let Some(command) = commanding.hits.get(index) else {
            return;
        };
        let run = run && !command.needs_argument();
        let name = format!("/{}", command.name);
        self.composer.update(cx, |composer, cx| {
            let spaced = composer.text()[commanding.range.end..].starts_with(char::is_whitespace);
            let written = if run || spaced { name } else { format!("{name} ") };
            composer.replace_range(commanding.range, &written, cx);
        });
        window.focus(&self.composer.focus_handle(cx));
        if run {
            self.submit(window, cx);
        }
        cx.notify();
    }

    /// Return or Tab with the list of commands open picks the one chosen,
    /// and goes no further: Return runs it, and Tab writes it out to type
    /// more after. With nothing found, they do what they always do.
    fn pick_highlighted_command(&mut self, run: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(highlight) = self
            .command_menu(cx)
            .filter(|commanding| !commanding.hits.is_empty())
            .map(|commanding| commanding.highlight)
        else {
            return false;
        };
        self.pick_command(highlight, run, window, cx);
        cx.stop_propagation();
        true
    }

    /// Esc closes the list; it stays closed until the message no longer
    /// starts with a command.
    fn dismiss_command(&mut self, cx: &mut Context<Self>) {
        if self.commanding.take().is_some() {
            self.command_dismissed = true;
            cx.notify();
        }
    }


    // ---- drawing ---------------------------------------------------------------

    /// The Markdown of entry `index`, read again only when its text, or
    /// what it may link to, changed.
    fn document(
        &mut self,
        index: usize,
        text: &str,
        streaming: bool,
        cx: &mut Context<Self>,
    ) -> Rc<Document> {
        if let Some((length, was_streaming, links_read, document)) = self.documents.get(&index) {
            if *length == text.len()
                && *was_streaming == streaming
                && (streaming || *links_read == self.links_read)
            {
                return document.clone();
            }
        }
        // Code is colored, and what it names linked, once a reply is whole;
        // until then it keeps changing.
        let document = if streaming {
            markdown::parse(text, &|_, _| Vec::new())
        } else {
            let mut document = markdown::parse(text, &crate::file_view::highlight_code);
            self.add_links(&mut document, cx);
            document
        };
        let document = Rc::new(document);
        self.documents.insert(
            index,
            (text.len(), streaming, self.links_read, document.clone()),
        );
        document
    }

    /// Makes the files and web addresses a reply names, as plain text or
    /// code, into links.
    fn add_links(&mut self, document: &mut Document, cx: &mut Context<Self>) {
        let bases = [self.cwd.clone()];
        // A file a chat on another machine names is not on this disk.
        let remote = self.remote.is_some();
        let probe = |path: &Path| if remote { None } else { links::fs_probe(path) };
        // A file named without all the folders it is in, as `main.rs`, is
        // looked for among the chat folder's files; of several that end
        // alike, the one beside a file named before it.
        let named_in: RefCell<Vec<PathBuf>> = RefCell::default();
        let missed = Cell::new(false);
        let elsewhere = |tail: &str| {
            if remote {
                return None;
            }
            let found = self.file_names.find(&self.files, tail, &named_in.borrow());
            missed.set(missed.get() || found.is_none());
            found.map(|index| self.files[index].path.clone())
        };
        markdown::add_links(document, &|text, code| {
            let found = links::find_links(text, code, &bases, &probe, &elsewhere);
            named_in.borrow_mut().extend(found.iter().filter_map(|(_, target)| match target {
                LinkTarget::File {
                    path,
                    is_dir: false,
                    ..
                } => path.parent().map(Path::to_path_buf),
                _ => None,
            }));
            found
                .into_iter()
                .map(|(range, target)| {
                    let address = match target {
                        LinkTarget::Url(url) => url,
                        // Keep a viewer's query and fragment separate from its filename.
                        LinkTarget::File { .. } if text[range.clone()].starts_with("file://") => {
                            text[range.clone()].to_owned()
                        }
                        LinkTarget::File { path, line, .. } => markdown::address(&path, line),
                    };
                    (range, address.into())
                })
                .collect()
        });
        // The files are listed the first time, and again if a name was not
        // found in a list that may be out of date; the replies are linked
        // again once they are.
        let stale = self
            .files_listed
            .is_none_or(|at| at.elapsed() > FILES_LIFETIME);
        if !remote && (self.files_listed.is_none() || missed.get() && stale) {
            self.list_files(cx);
        }
    }

    fn render_row(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.transcript.entries.get(index).cloned() else {
            return self.render_footer_row(cx);
        };
        let body = match entry {
            Entry::User(text) => self.render_user(index, &text, cx),
            Entry::Text(text) => {
                let document = self.document(index, &text.text, text.streaming, cx);
                div()
                    .w_full()
                    .pt(px(10.))
                    .flex()
                    .flex_col()
                    .gap(px(9.))
                    .children(markdown::render_blocks(
                        &document,
                        &self.cwd,
                        // A picture a chat on another machine names is on
                        // that machine's disk, not this one's.
                        self.remote.is_none(),
                        &self.selection,
                        self.found(),
                        index * ROWS_PER_ENTRY,
                    ))
                    .into_any_element()
            }
            Entry::Thinking(thinking) => self.render_thinking(index, &thinking, cx),
            Entry::Tool(tool) => self.render_tool(index, &tool, cx),
            Entry::Ask(ask) => self.render_ask(index, &ask, cx),
            Entry::Notice { error, text } => render_notice(error, self.message_text(index, &text)),
            Entry::TurnEnd(TurnEnd { error: Some(error), .. }) => {
                render_notice(true, self.message_text(index, &error))
            }
            Entry::TurnEnd(end) => render_turn_end(&end),
        };
        centered(body)
    }

    fn message_text(&self, index: usize, text: &str) -> selection::Selectable {
        let row = index * ROWS_PER_ENTRY;
        let text: SharedString = text.to_string().into();
        let marks = self.found().highlights(row, 0, &text);
        let mut styled = StyledText::new(text.clone());
        if !marks.is_empty() {
            styled = styled.with_highlights(marks);
        }
        self.selection.text(row, 0, text, styled)
    }

    fn render_user(&self, index: usize, text: &str, cx: &mut Context<Self>) -> AnyElement {
        if let Some(editing) = self.editing.as_ref().filter(|editing| editing.entry == index) {
            return self.render_edit(index, editing, cx);
        }
        let editable = self.can_edit(index);
        let going_back = self.pending_edit.as_ref().is_some_and(|pending| pending.entry == index);
        div()
            .w_full()
            .pt(px(if index == 0 { 18. } else { 22. }))
            .pb(px(2.))
            .child(
                div()
                    .id(("user", index))
                    .group("user-message")
                    .relative()
                    .w_full()
                    .px(px(12.))
                    .when(editable, |bubble| bubble.pr(px(34.)))
                    .py(px(9.))
                    .rounded(px(style::RADIUS))
                    .bg(style::surface())
                    .border_1()
                    .border_color(style::edge())
                    .text_color(theme::text())
                    .when(going_back, |bubble| bubble.opacity(0.55))
                    .child(style::brushed_all(style::RADIUS - 1.))
                    .child(self.message_text(index, text))
                    .when(editable, |bubble| {
                        bubble
                            .hover(|style| style.border_color(theme::border_strong()))
                            .child(
                                div()
                                    .absolute()
                                    .top(px(7.))
                                    .right(px(7.))
                                    .size(px(20.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(style::BUTTON_RADIUS))
                                    .invisible()
                                    .group_hover("user-message", |style| style.visible())
                                    .child(icon("pencil", px(12.), theme::text_muted())),
                            )
                            // A click, not a drag to select, opens it to be
                            // changed.
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this.selection.range().is_none() {
                                    this.start_edit(index, window, cx);
                                }
                            }))
                    }),
            )
            .into_any_element()
    }

    /// One of the person's messages, open to be changed.
    fn render_edit(&self, index: usize, editing: &Editing, cx: &mut Context<Self>) -> AnyElement {
        let below = match (&editing.files, editing.asking) {
            (Preview::Ready(Some(files)), true) => {
                let count = if files.files == 1 {
                    "1 file".to_string()
                } else {
                    format!("{} files", files.files)
                };
                div()
                    .pt(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(style::SMALL_TEXT + 0.5))
                            .text_color(theme::text_muted())
                            .child(format!(
                                "This chat changed {count} after this message (+{} −{}). Put them back as they were before sending?",
                                files.insertions, files.deletions
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(
                                primary_button(("edit-revert", index), "Put files back and send", true)
                                    .on_click(cx.listener(|this, _, _, cx| this.send_edit(true, cx))),
                            )
                            .child(
                                button(("edit-keep", index), "Keep files and send".to_string(), false)
                                    .on_click(cx.listener(|this, _, _, cx| this.send_edit(false, cx))),
                            )
                            .child(
                                button(("edit-cancel", index), "Cancel".to_string(), false)
                                    .on_click(cx.listener(|this, _, window, cx| this.cancel_edit(window, cx))),
                            ),
                    )
                    .into_any_element()
            }
            _ => div()
                .pt(px(6.))
                .text_size(px(style::SMALL_TEXT))
                .text_color(theme::text_faint())
                .child(if editing.submitted {
                    "Checking what this chat changed since…".to_string()
                } else {
                    format!(
                        "{} sends this in place of the original, dropping what came after · Esc cancels",
                        keys("Return", "Enter")
                    )
                })
                .into_any_element(),
        };
        div()
            .w_full()
            .pt(px(if index == 0 { 18. } else { 22. }))
            .pb(px(2.))
            // Clicks in here are the box's own, not the start of a selection
            // in the conversation round it.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .relative()
                    .w_full()
                    .px(px(12.))
                    .py(px(9.))
                    .rounded(px(style::RADIUS))
                    .bg(style::surface())
                    .border_1()
                    .border_color(style::mix(style::edge(), theme::accent(), 0.5))
                    .text_color(theme::text())
                    .child(style::brushed_all(style::RADIUS - 1.))
                    .child(editing.input.clone()),
            )
            .child(below)
            .into_any_element()
    }

    fn render_thinking(&self, index: usize, thinking: &Thinking, cx: &mut Context<Self>) -> AnyElement {
        let open = self.is_open(index);
        let has_text = !thinking.text.trim().is_empty();
        let label: SharedString = if thinking.streaming {
            "Thinking".into()
        } else {
            match thinking.seconds {
                Some(seconds) if seconds > 0 => format!("Thought for {seconds}s").into(),
                Some(_) => "Thought briefly".into(),
                None => "Thought".into(),
            }
        };
        let label = div().child(label);
        let label = if thinking.streaming {
            shimmer(label, ("thinking", index)).into_any_element()
        } else {
            label.into_any_element()
        };
        div()
            .w_full()
            .pt(px(6.))
            .flex()
            .flex_col()
            .child(
                div()
                    .id(("thinking", index))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(style::SMALL_TEXT + 0.5))
                    .text_color(theme::text_faint())
                    .when(has_text, |row| {
                        row.cursor_pointer()
                            .hover(|style| style.text_color(theme::text_muted()))
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(index, cx)))
                    })
                    .child(icon("lightbulb", px(13.), theme::text_faint()))
                    .child(label)
                    .when(has_text, |row| {
                        row.child(icon(
                            if open { "chevron-down" } else { "chevron-right" },
                            px(11.),
                            theme::text_faint(),
                        ))
                    }),
            )
            .when(open && has_text, |column| {
                column.child(
                    div()
                        .ml(px(6.))
                        .mt(px(2.))
                        .mb(px(4.))
                        .pl(px(12.))
                        .border_l_2()
                        .border_color(theme::border())
                        .text_size(px(style::SMALL_TEXT + 0.5))
                        .line_height(relative(1.55))
                        .text_color(theme::text_muted())
                        .child(SharedString::from(thinking.text.trim().to_string())),
                )
            })
            .into_any_element()
    }

    fn render_tool(&mut self, index: usize, tool: &Tool, cx: &mut Context<Self>) -> AnyElement {
        match tool.kind {
            kind if kind.edits() && tool.diff.as_ref().is_some_and(|diff| !diff.lines.is_empty()) => {
                self.render_change(index, tool, cx)
            }
            ToolKind::Command if self.is_open(index) => self.render_command(index, tool, cx),
            ToolKind::Command => self.render_command_line(index, tool, cx),
            ToolKind::Todo => render_todos(tool),
            ToolKind::Plan if !tool.output.trim().is_empty() => self.render_plan(index, tool, cx),
            _ => self.render_tool_row(index, tool, cx),
        }
    }

    /// A tool call on one quiet line: what it did, and to what.
    fn render_tool_row(&self, index: usize, tool: &Tool, cx: &mut Context<Self>) -> AnyElement {
        let running = tool.status == ToolStatus::Running;
        let has_output = !tool.output.trim().is_empty() && !running;
        let open = has_output && self.is_open(index);
        let verb = match tool.kind {
            ToolKind::Other => tool.name.clone(),
            kind => kind.verb(running).to_string(),
        };
        let verb = div()
            .flex_none()
            .text_color(theme::text_muted())
            .child(SharedString::from(verb));
        let verb = if running {
            shimmer(verb, ("tool-verb", index)).into_any_element()
        } else {
            verb.into_any_element()
        };
        let path = tool.path.clone();
        // A file by that name here is not the one on the other machine.
        let openable = path.filter(|path| self.remote.is_none() && path.exists());
        let subject = div()
            .id(("tool-subject", index))
            .min_w_0()
            .truncate()
            .text_color(theme::text())
            .when(tool.kind == ToolKind::Search, |subject| {
                subject.font_family(theme::MONO_FONT).text_size(px(style::CODE_TEXT))
            })
            .child(SharedString::from(one_line(&tool.subject)))
            .when_some(openable, |subject, path| {
                subject
                    .cursor_pointer()
                    .hover(|style| style.text_color(theme::accent()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_path(path.clone(), None, cx)
                    }))
            });
        let mut detail = tool.detail.clone();
        if tool.steps > 0 {
            let steps = format!("{} step{}", tool.steps, if tool.steps == 1 { "" } else { "s" });
            detail = if detail.is_empty() {
                steps
            } else {
                format!("{detail} · {steps}")
            };
        }
        let row = div()
            .id(("tool", index))
            .w_full()
            .h(px(25.))
            .flex()
            .items_center()
            .gap(px(7.))
            .text_size(px(style::SMALL_TEXT + 0.5))
            .child(icon(tool_icon(tool.kind), px(13.), tool_tint(tool)))
            .child(verb)
            .child(subject)
            .when(!detail.is_empty(), |row| {
                row.child(
                    div()
                        .flex_none()
                        .max_w(px(260.))
                        .truncate()
                        .text_color(theme::text_faint())
                        .child(SharedString::from(detail)),
                )
            })
            .when(tool.status == ToolStatus::Failed, |row| {
                row.child(icon("circle-alert", px(12.), theme::red()))
            })
            .when(has_output, |row| {
                row.cursor_pointer()
                    .child(icon(
                        if open { "chevron-down" } else { "chevron-right" },
                        px(11.),
                        theme::text_faint(),
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(index, cx)))
            });
        div()
            .w_full()
            .pt(px(2.))
            .flex()
            .flex_col()
            .child(row)
            .when(open, |column| column.child(output_box(&tool.output, None, ("tool-output", index))))
            .into_any_element()
    }

    /// A change to a file: its name, the lines added and removed, and the
    /// lines themselves.
    fn render_change(&self, index: usize, tool: &Tool, cx: &mut Context<Self>) -> AnyElement {
        let Some(diff) = &tool.diff else {
            return div().into_any_element();
        };
        let running = tool.status == ToolStatus::Running;
        let open = self.is_open(index);
        let long = diff.lines.len() > DIFF_PREVIEW_LINES;
        let shown = if open || !long {
            diff.lines.len()
        } else {
            DIFF_PREVIEW_LINES
        };
        let (name, folder) = split_path(&tool.subject);
        // A click on the card opens the file it changed, at the line
        // clicked; a file by that name here is not the one on the other
        // machine, and one deleted cannot be opened.
        let openable = tool
            .path
            .clone()
            .filter(|path| self.remote.is_none() && path.is_file());
        let number_width = diff
            .lines
            .iter()
            .filter_map(|line| line.number)
            .max()
            .unwrap_or(1)
            .to_string()
            .len()
            .max(2) as f32
            * 7.2
            + 10.;
        let lines: Vec<AnyElement> = diff.lines[..shown]
            .iter()
            .enumerate()
            .map(|(row, line)| {
                let (background, mark, color) = match line.kind {
                    LineKind::Added => (Some(style::added_bg()), "+", theme::green()),
                    LineKind::Removed => (Some(style::removed_bg()), "−", theme::red()),
                    LineKind::Context => (None, " ", theme::text_faint()),
                    LineKind::Gap => (None, "", theme::text_faint()),
                };
                if line.kind == LineKind::Gap {
                    return div()
                        .id(("change-line", row))
                        .h(px(16.))
                        .w_full()
                        .flex()
                        .items_center()
                        .pl(px(number_width + 22.))
                        .text_color(theme::text_faint())
                        .child("⋯")
                        .when_some(openable.clone(), |gap, path| {
                            gap.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                                this.open_path(path.clone(), None, cx)
                            }))
                        })
                        .into_any_element();
                }
                let number: SharedString = line
                    .number
                    .map(|number| number.to_string())
                    .unwrap_or_default()
                    .into();
                let at = line_in_new_file(&diff.lines, row);
                div()
                    .id(("change-line", row))
                    .w_full()
                    .min_h(px(18.))
                    .flex()
                    .when_some(background, |row, background| row.bg(background))
                    .when_some(openable.clone(), |row, path| {
                        row.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                            this.open_path(path.clone(), at, cx)
                        }))
                    })
                    .child(
                        div()
                            .flex_none()
                            .w(px(number_width))
                            .pr(px(6.))
                            .flex()
                            .justify_end()
                            .text_color(theme::text_faint())
                            .child(number),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(px(14.))
                            .text_color(color)
                            .child(mark),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .pr(px(10.))
                            .text_color(theme::text())
                            .child(SharedString::from(line.text.replace('\t', "    "))),
                    )
                    .into_any_element()
            })
            .collect();
        let verb = div()
            .flex_none()
            .text_color(theme::text_muted())
            .child(tool.kind.verb(running));
        let verb = if running {
            shimmer(verb, ("change-verb", index)).into_any_element()
        } else {
            verb.into_any_element()
        };
        let header = div()
            .id(("change-header", index))
            .group("change-header")
            .relative()
            .h(px(30.))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(7.))
            .bg(style::surface())
            .child(style::brushed_top(style::RADIUS - 1.))
            .border_b_1()
            .border_color(style::edge())
            .text_size(px(style::SMALL_TEXT + 0.5))
            .child(icon(tool_icon(tool.kind), px(13.), tool_tint(tool)))
            .child(verb)
            .child(
                div()
                    .flex_none()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text())
                    .when(openable.is_some(), |name| {
                        name.group_hover("change-header", |style| style.text_color(theme::accent()))
                    })
                    .child(SharedString::from(name)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(theme::text_faint())
                    .child(SharedString::from(folder)),
            )
            .when(!tool.detail.is_empty(), |header| {
                header.child(
                    div()
                        .flex_none()
                        .text_color(theme::text_faint())
                        .child(SharedString::from(tool.detail.clone())),
                )
            })
            .child(div().flex_1())
            .child(counts(diff.added, diff.removed))
            .when(tool.status == ToolStatus::Failed, |header| {
                header.child(icon("circle-alert", px(12.), theme::red()))
            })
            .when_some(openable.clone(), |header, path| {
                let open = path.clone();
                header
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.open_path(open.clone(), None, cx)))
                    .child(
                        div()
                            .id(("change-open", index))
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::bg_hover()))
                            .child(icon("external", px(12.), theme::text_muted()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_path(path.clone(), None, cx)
                            })),
                    )
            });
        let more = diff.lines.len().saturating_sub(shown);
        card(("change", index))
            .child(header)
            .child(
                div()
                    .id(("change-lines", index))
                    .w_full()
                    .py(px(4.))
                    .overflow_x_scroll()
                    .font_family(theme::MONO_FONT)
                    .text_size(px(style::CODE_TEXT))
                    .line_height(px(18.))
                    .children(lines),
            )
            .when(long || diff.truncated, |card| {
                let label: SharedString = if open {
                    if diff.truncated {
                        "Show less · the rest of this change is not shown".into()
                    } else {
                        "Show less".into()
                    }
                } else {
                    format!("Show {more} more line{}", if more == 1 { "" } else { "s" }).into()
                };
                card.child(
                    div()
                        .id(("change-more", index))
                        .h(px(26.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(5.))
                        .border_t_1()
                        .border_color(style::edge())
                        .text_size(px(style::SMALL_TEXT))
                        .text_color(theme::text_muted())
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::bg_hover()).text_color(theme::text()))
                        .child(icon(
                            if open { "chevron-up" } else { "chevron-down" },
                            px(11.),
                            theme::text_faint(),
                        ))
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle(index, cx))),
                )
            })
            .into_any_element()
    }

    /// A command folded to one line, as it is until opened: what it is for,
    /// or failing that what was run, and whether it went wrong.
    fn render_command_line(&self, index: usize, tool: &Tool, cx: &mut Context<Self>) -> AnyElement {
        let running = tool.status == ToolStatus::Running;
        let exit = command_exit(tool);
        let description = command_description(tool);
        // What pulses while the command runs: the word for it, or with a
        // description, which needs no such word, the description.
        let pulsing = |part: gpui::Div| {
            if running {
                shimmer(part, ("command-line-state", index)).into_any_element()
            } else {
                part.into_any_element()
            }
        };
        let verb = description.is_none().then(|| {
            pulsing(
                div()
                    .flex_none()
                    .text_color(theme::text_muted())
                    .child(ToolKind::Command.verb(running)),
            )
        });
        let label = div().min_w_0().truncate().text_color(theme::text());
        let label = match description {
            Some(description) => pulsing(label.child(SharedString::from(one_line(description)))),
            None => label
                .font_family(theme::MONO_FONT)
                .text_size(px(style::CODE_TEXT))
                .child(SharedString::from(one_line(&tool.subject)))
                .into_any_element(),
        };
        let row = div()
            .id(("command-line", index))
            .w_full()
            .h(px(25.))
            .flex()
            .items_center()
            .gap(px(7.))
            .text_size(px(style::SMALL_TEXT + 0.5))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(index, cx)))
            .child(icon("terminal", px(13.), tool_tint(tool)))
            .children(verb)
            .child(label)
            .when(tool.status == ToolStatus::Failed, |row| {
                row.child(icon("circle-alert", px(12.), theme::red()))
                    .when_some(exit, |row, exit| {
                        row.child(
                            div()
                                .flex_none()
                                .text_color(theme::red())
                                .child(SharedString::from(exit.to_string())),
                        )
                    })
            })
            .when(tool.status == ToolStatus::Stopped, |row| {
                row.child(div().flex_none().text_color(theme::text_faint()).child("Stopped"))
            })
            .child(icon("chevron-right", px(11.), theme::text_faint()));
        div().w_full().pt(px(2.)).child(row).into_any_element()
    }

    /// A command opened: what was run, whether it worked, and what it
    /// printed. A press on what was run folds it again.
    fn render_command(&self, index: usize, tool: &Tool, cx: &mut Context<Self>) -> AnyElement {
        let running = tool.status == ToolStatus::Running;
        let has_output = !tool.output.trim().is_empty();
        let state = match tool.status {
            ToolStatus::Running => shimmer(
                div().text_color(theme::text_faint()).child("Running"),
                ("command-state", index),
            )
            .into_any_element(),
            ToolStatus::Done => icon("check", px(12.), theme::green()).into_any_element(),
            ToolStatus::Failed => div()
                .flex()
                .items_center()
                .gap(px(4.))
                .text_color(theme::red())
                .child(icon("circle-alert", px(12.), theme::red()))
                .when_some(command_exit(tool), |state, exit| {
                    state.child(SharedString::from(exit.to_string()))
                })
                .into_any_element(),
            ToolStatus::Stopped => div()
                .text_color(theme::text_faint())
                .child("Stopped")
                .into_any_element(),
        };
        let description = command_description(tool).map(str::to_string);
        let header = div()
            .id(("command-header", index))
            .relative()
            .min_h(px(30.))
            .px(px(10.))
            .py(px(6.))
            .flex()
            .items_start()
            .gap(px(8.))
            .bg(style::surface())
            .child(if has_output {
                style::brushed_top(style::RADIUS - 1.).into_any_element()
            } else {
                style::brushed_all(style::RADIUS - 1.).into_any_element()
            })
            .when(has_output, |header| header.border_b_1().border_color(style::edge()))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(index, cx)))
            .child(div().pt(px(2.)).child(icon("terminal", px(13.), theme::text_faint())))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .when_some(description, |column, description| {
                        column.child(
                            div()
                                .text_size(px(style::SMALL_TEXT))
                                .text_color(theme::text_muted())
                                .child(SharedString::from(description)),
                        )
                    })
                    .child(
                        div()
                            .font_family(theme::MONO_FONT)
                            .text_size(px(style::CODE_TEXT))
                            .line_height(px(18.))
                            .text_color(theme::text())
                            .child(SharedString::from(clip_lines(&tool.subject, 6))),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .pt(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(style::SMALL_TEXT))
                    .child(state)
                    .child(icon("chevron-down", px(11.), theme::text_faint())),
            );
        let output = if running {
            last_lines(&tool.output, LIVE_OUTPUT_LINES)
        } else {
            tool.output.clone()
        };
        card(("command", index))
            .child(header)
            .when(has_output, |card| {
                card.child(output_box(&output, Some(px(240.)), ("command-output", index)))
            })
            .into_any_element()
    }

    fn render_plan(&mut self, index: usize, tool: &Tool, cx: &mut Context<Self>) -> AnyElement {
        let document = self.document(index, &tool.output, false, cx);
        card(("plan", index))
            .child(
                div()
                    .relative()
                    .h(px(30.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .bg(style::surface())
                    .child(style::brushed_top(style::RADIUS - 1.))
                    .border_b_1()
                    .border_color(style::edge())
                    .text_size(px(style::SMALL_TEXT + 0.5))
                    .text_color(theme::text_muted())
                    .child(icon("checklist", px(13.), theme::accent()))
                    .child("Plan"),
            )
            .child(
                div()
                    .px(px(14.))
                    .py(px(10.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .children(markdown::render_blocks(
                        &document,
                        &self.cwd,
                        // A picture a chat on another machine names is on
                        // that machine's disk, not this one's.
                        self.remote.is_none(),
                        &self.selection,
                        self.found(),
                        index * ROWS_PER_ENTRY,
                    )),
            )
            .into_any_element()
    }

    fn render_ask(&self, index: usize, ask: &Ask, cx: &mut Context<Self>) -> AnyElement {
        let waiting = ask.answered.is_none();
        let picks = self.picks.get(&ask.request).cloned().unwrap_or_default();
        let picked = |question: &str, option: &str| {
            picks.iter().any(|(asked, chosen)| {
                asked == question && chosen.split(", ").any(|label| label == option)
            })
        };
        let questions: Vec<AnyElement> = ask
            .questions
            .iter()
            .enumerate()
            .map(|(number, question)| {
                let options: Vec<AnyElement> = question
                    .options
                    .iter()
                    .enumerate()
                    .map(|(choice, option)| {
                        let selected = picked(&question.text, option);
                        let request = ask.request.clone();
                        let asked = question.text.clone();
                        let label = option.clone();
                        let multiple = question.multiple;
                        button(
                            ("ask-option", index * 1000 + number * 50 + choice),
                            option.clone(),
                            selected,
                        )
                        .when(waiting, |button| {
                            button.on_click(cx.listener(move |this, _, _, cx| {
                                this.pick(request.clone(), asked.clone(), label.clone(), multiple, cx)
                            }))
                        })
                        .into_any_element()
                    })
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .when(!question.header.is_empty(), |column| {
                        column.child(
                            div()
                                .text_size(px(style::SMALL_TEXT - 1.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text_faint())
                                .child(SharedString::from(question.header.to_uppercase())),
                        )
                    })
                    .child(div().text_color(theme::text()).child(SharedString::from(question.text.clone())))
                    .child(div().flex().flex_wrap().gap(px(6.)).children(options))
                    .into_any_element()
            })
            .collect();
        let all_picked = !ask.questions.is_empty()
            && ask
                .questions
                .iter()
                .all(|question| picks.iter().any(|(asked, _)| *asked == question.text));
        let mut buttons: Vec<AnyElement> = Vec::new();
        if waiting && !ask.questions.is_empty() {
            let request = ask.request.clone();
            buttons.push(
                primary_button(("ask-send", index), "Send answers", all_picked)
                    .when(all_picked, |button| {
                        button.on_click(cx.listener(move |this, _, _, cx| {
                            this.answer(request.clone(), Answer::Allow, "Answered".into(), cx)
                        }))
                    })
                    .into_any_element(),
            );
        }
        if waiting {
            for (number, choice) in ask.choices.iter().enumerate() {
                let request = ask.request.clone();
                let answer = choice.answer;
                let label = match answer {
                    Answer::Allow => "Allowed",
                    Answer::AlwaysAllow => "Always allowed",
                    Answer::Deny => "Denied",
                }
                .to_string();
                let id = ("ask-choice", index * 10 + number);
                let element = if number == 0 && ask.questions.is_empty() {
                    primary_button(id, choice.label.clone(), true)
                } else {
                    button(id, choice.label.clone(), false)
                };
                buttons.push(
                    element
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.answer(request.clone(), answer, label.clone(), cx)
                        }))
                        .into_any_element(),
                );
            }
        }
        let tint = if waiting {
            theme::accent()
        } else {
            style::edge()
        };
        div()
            .w_full()
            .pt(px(8.))
            .child(
                div()
                    .id(("ask", index))
                    .relative()
                    .w_full()
                    .rounded(px(style::RADIUS))
                    .border_1()
                    .border_color(tint)
                    .bg(style::surface())
                    .overflow_hidden()
                    .child(style::brushed_all(style::RADIUS - 1.))
                    .child(
                        div()
                            .p(px(12.))
                            .flex()
                            .flex_col()
                            .gap(px(9.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .child(icon(
                                        if ask.questions.is_empty() { "shield" } else { "chat" },
                                        px(14.),
                                        if waiting { theme::accent() } else { theme::text_faint() },
                                    ))
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::text())
                                            .child(SharedString::from(ask.title.clone())),
                                    ),
                            )
                            .when(!ask.detail.is_empty(), |column| {
                                column.child(
                                    div()
                                        .px(px(10.))
                                        .py(px(7.))
                                        .rounded(px(style::BUTTON_RADIUS))
                                        .bg(style::inset())
                                        .border_1()
                                        .border_color(style::edge())
                                        .font_family(theme::MONO_FONT)
                                        .text_size(px(style::CODE_TEXT))
                                        .text_color(theme::text())
                                        .child(SharedString::from(clip_lines(&ask.detail, 12))),
                                )
                            })
                            .children(questions)
                            .when(!buttons.is_empty(), |column| {
                                column.child(div().flex().flex_wrap().gap(px(7.)).children(buttons))
                            })
                            .when_some(ask.answered.clone(), |column, answered| {
                                column.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .text_size(px(style::SMALL_TEXT))
                                        .text_color(theme::text_faint())
                                        .child(icon("check", px(12.), theme::text_faint()))
                                        .child(SharedString::from(answered)),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    /// The last row: what the agent is doing, or why it stopped.
    fn render_footer_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let inner = match &self.state {
            State::Starting if self.transcript.entries.is_empty() => {
                return self.render_welcome(true);
            }
            _ if self.transcript.entries.is_empty() && !matches!(self.state, State::Exited(Some(_))) => {
                return self.render_welcome(false);
            }
            State::Starting => working_line("starting", &format!("Starting {}", self.agent.label())),
            State::Exited(message) => {
                let text: SharedString = match message {
                    Some(message) => message.clone().into(),
                    None => format!("{} has stopped.", self.agent.label()).into(),
                };
                div()
                    .w_full()
                    .pt(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .text_size(px(style::SMALL_TEXT + 0.5))
                    .text_color(if message.is_some() {
                        theme::red()
                    } else {
                        theme::text_muted()
                    })
                    .child(div().flex_1().min_w_0().child(text))
                    .when(self.signed_out, |row| row.child(self.sign_in_button(cx)))
                    .child(
                        button(("restart", self.id), "Restart".to_string(), false)
                            .on_click(cx.listener(|this, _, _, cx| this.restart(cx))),
                    )
                    .into_any_element()
            }
            // It runs, but said it is not signed in: the way to sign in
            // stays under what it said until a turn goes through.
            State::Running if self.signed_out && !self.transcript.working => {
                let text = match self.machine() {
                    Some(machine) => format!("{} isn't signed in on {machine}.", product(self.agent)),
                    None => format!("{} isn't signed in.", product(self.agent)),
                };
                div()
                    .w_full()
                    .pt(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .text_size(px(style::SMALL_TEXT + 0.5))
                    .text_color(theme::text_muted())
                    .child(div().flex_1().min_w_0().child(SharedString::from(text)))
                    .child(self.sign_in_button(cx))
                    .into_any_element()
            }
            State::Running if self.transcript.waiting_on_answer() => {
                div().h(px(8.)).into_any_element()
            }
            State::Running if self.transcript.working => {
                // Shown only while nothing above is visibly under way.
                let moving = match self.transcript.entries.last() {
                    Some(Entry::Tool(tool)) => tool.status == ToolStatus::Running,
                    Some(Entry::Thinking(thinking)) => thinking.streaming,
                    Some(Entry::Text(text)) => text.streaming,
                    _ => false,
                };
                if moving {
                    div().h(px(8.)).into_any_element()
                } else {
                    working_line("working", "Thinking")
                }
            }
            State::Running => div().h(px(8.)).into_any_element(),
        };
        centered(div().w_full().pb(px(18.)).child(inner).into_any_element())
    }

    /// Opens the agent's own sign-in in a terminal beside the chat.
    fn sign_in_button(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        button(("sign-in", self.id), "Sign in".to_string(), true)
            .on_click(cx.listener(|_, _, _, cx| cx.emit(AgentEvent::SignIn)))
    }

    /// What a new chat shows before anything is said.
    fn render_welcome(&self, starting: bool) -> AnyElement {
        let tint = match self.agent {
            Agent::Claude => theme::claude(),
            Agent::Codex => theme::codex(),
        };
        let name = match self.agent {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
        };
        let folder = match self.machine() {
            // Where the chat can be moved from is said while it still can.
            Some(machine) => format!("{} on {machine} \u{00b7} /cd moves it", self.shown_folder()),
            None => self.shown_folder(),
        };
        div()
            .w_full()
            .h(px(320.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .child(
                div()
                    .relative()
                    .size(px(44.))
                    .rounded(px(style::COMPOSER_RADIUS))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(style::surface())
                    .border_1()
                    .border_color(style::edge())
                    .child(style::brushed_all(style::COMPOSER_RADIUS - 1.))
                    .child(icon("sparkle", px(20.), tint)),
            )
            .child(
                div()
                    .text_size(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(name),
            )
            .child(
                div()
                    .text_size(px(style::SMALL_TEXT))
                    .text_color(theme::text_faint())
                    .child(SharedString::from(folder)),
            )
            .when(starting, |column| {
                column.child(working_line("welcome", &format!("Starting {}", self.agent.label())))
            })
            .into_any_element()
    }

    /// The files this chat changed, in the order it first changed them.
    pub fn changed_paths(&self) -> Vec<PathBuf> {
        self.transcript
            .changed_files()
            .into_iter()
            .map(|(path, ..)| crate::links::normalize(&path))
            .collect()
    }

    /// What this chat did to the file at `path`.
    pub fn edits_to(&self, path: &Path) -> FileEdits {
        self.transcript.edits_to(path)
    }

    /// How many changes to files this chat has made, to notice another.
    pub fn edit_count(&self) -> usize {
        self.transcript.edit_count()
    }

    fn render_changed_files(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let files = self.transcript.changed_files();
        if files.is_empty() {
            return None;
        }
        let added: usize = files.iter().map(|file| file.2).sum();
        let removed: usize = files.iter().map(|file| file.3).sum();
        let open = self.files_open;
        // Review starts at the first file there is to look at.
        let first = files
            .iter()
            .map(|file| file.0.clone())
            .find(|path| self.remote.is_none() && self.transcript.changed(path));
        let rows: Vec<AnyElement> = if open {
            files
                .iter()
                .enumerate()
                .map(|(number, (path, shown, added, removed))| {
                    let path = path.clone();
                    let (name, folder) = split_path(shown);
                    div()
                        .id(("changed-file", number))
                        .h(px(26.))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::bg_hover()))
                        .child(icon("file", px(12.), theme::text_faint()))
                        .child(div().flex_none().text_color(theme::text()).child(SharedString::from(name)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(theme::text_faint())
                                .child(SharedString::from(folder)),
                        )
                        .child(counts(*added, *removed))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_path(path.clone(), None, cx)
                        }))
                        .into_any_element()
                })
                .collect()
        } else {
            Vec::new()
        };
        let label: SharedString = format!(
            "{} file{} changed",
            files.len(),
            if files.len() == 1 { "" } else { "s" }
        )
        .into();
        Some(
            div()
                .mx(px(12.))
                .px(px(4.))
                .pt(px(3.))
                .pb(px(if open { 6. } else { 3. }))
                .relative()
                .rounded_t(px(style::COMPOSER_RADIUS))
                .border_1()
                .border_b_0()
                .border_color(style::edge())
                .bg(style::surface())
                .child(style::brushed_top(style::COMPOSER_RADIUS - 1.))
                .text_size(px(style::SMALL_TEXT))
                .child(
                    div()
                        .id("changed-files")
                        .h(px(26.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::bg_hover()))
                        .child(icon(
                            if open { "chevron-down" } else { "chevron-right" },
                            px(11.),
                            theme::text_faint(),
                        ))
                        .child(div().text_color(theme::text_muted()).child(label))
                        .child(counts(added, removed))
                        .child(div().flex_1())
                        .when_some(first, |row, first| {
                            row.child(
                                div()
                                    .id("review-changes")
                                    .h(px(20.))
                                    .px(px(8.))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .rounded(px(style::BUTTON_RADIUS))
                                    .border_1()
                                    .border_color(style::edge())
                                    .bg(style::inset())
                                    .text_color(theme::text())
                                    .hover(|style| style.border_color(theme::border_strong()))
                                    .child(icon("eye", px(11.), theme::text_muted()))
                                    .child("Review")
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.stop_propagation();
                                        cx.emit(AgentEvent::Review {
                                            path: first.clone(),
                                            line: None,
                                        });
                                    })),
                            )
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.files_open = !this.files_open;
                            cx.notify();
                        })),
                )
                .children(rows)
                .into_any_element(),
        )
    }

    /// The box messages are typed in: Return sends, Esc stops the agent.
    fn render_composer(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let focused = self.composer.focus_handle(cx).is_focused(window);
        let working = self.transcript.working;
        let picker = self.render_model_picker(window, cx);
        let menu = self.model_menu.then(|| self.render_model_menu(window, cx));
        let command_menu = (focused && !self.model_menu)
            .then(|| self.render_command_menu(window, cx))
            .flatten();
        let mention_menu = (focused && !self.model_menu && command_menu.is_none())
            .then(|| self.render_mention_menu(cx))
            .flatten();
        let controls = usize::from(working) + usize::from(self.usage.is_some());
        // The text keeps clear of the buttons in the corner.
        let reserved = 28. * controls as f32 + picker.as_ref().map_or(0., |(width, _)| width + 4.);
        div()
            .w_full()
            .px(px(12.))
            .pb(px(12.))
            .child(
                div()
                    .relative()
                    .w_full()
                    .rounded(px(style::COMPOSER_RADIUS))
                    .bg(style::surface())
                    .border_1()
                    .border_color(if focused {
                        style::mix(style::edge(), theme::accent(), 0.5)
                    } else {
                        style::edge()
                    })
                    .child(style::brushed_all(style::COMPOSER_RADIUS - 1.))
                    // While the list of commands for a `/`, or of files for
                    // an `@`, is open, the arrows go through it, Return or Tab
                    // picks, and Esc closes it.
                    .capture_action(cx.listener(|this, _: &text_input::MoveUp, _, cx| {
                        if this.command_menu(cx).is_some() {
                            this.move_command_highlight(false, cx);
                            cx.stop_propagation();
                        } else if this.mention_menu(cx).is_some() {
                            this.move_mention_highlight(false, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &text_input::MoveDown, _, cx| {
                        if this.command_menu(cx).is_some() {
                            this.move_command_highlight(true, cx);
                            cx.stop_propagation();
                        } else if this.mention_menu(cx).is_some() {
                            this.move_mention_highlight(true, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &text_input::Submit, window, cx| {
                        if !this.pick_highlighted_command(true, window, cx) {
                            this.pick_highlighted_mention(window, cx);
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &text_input::Indent, window, cx| {
                        if !this.pick_highlighted_command(false, window, cx) {
                            this.pick_highlighted_mention(window, cx);
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &text_input::Cancel, _, cx| {
                        if this.command_menu(cx).is_some() {
                            this.dismiss_command(cx);
                            cx.stop_propagation();
                        } else if this.mention_menu(cx).is_some() {
                            this.dismiss_mention(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(
                        div()
                            .px(px(12.))
                            .when(reserved > 0., |field| field.pr(px(10. + reserved)))
                            .py(px(9.))
                            .min_h(px(20.))
                            .text_size(px(style::TEXT_SIZE))
                            .text_color(theme::text())
                            .child(self.composer.clone()),
                    )
                    .when(reserved > 0., |field| {
                        field.child(
                            div()
                                .absolute()
                                .right(px(7.))
                                .bottom(px(8.))
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .children(picker.map(|(_, picker)| picker))
                                .when(working, |row| row.child(render_stop(cx)))
                                .children(self.usage.map(|(tokens, window)| {
                                    render_context(tokens, window, cx.entity().downgrade())
                                })),
                        )
                    })
                    .children(menu)
                    .children(command_menu)
                    .children(mention_menu),
            )
            .into_any_element()
    }

    /// Return or Tab with the list of files open picks the one chosen, and
    /// goes no further. With nothing found, they do what they always do.
    fn pick_highlighted_mention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(highlight) = self
            .mention_menu(cx)
            .filter(|mentioning| !mentioning.hits.is_empty())
            .map(|mentioning| mentioning.highlight)
        else {
            return;
        };
        self.pick_mention(highlight, window, cx);
        cx.stop_propagation();
    }

    /// The commands offered for the `/` command being typed, opening
    /// upwards from above the message box at its left edge: each one's
    /// name, its other names, and what it does.
    fn render_command_menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let commanding = self.command_menu(cx)?;
        let hint = |text: String| {
            div()
                .px(px(8.))
                .py(px(5.))
                .text_color(theme::text_faint())
                .child(text)
                .into_any_element()
        };
        let mut rows: Vec<AnyElement> = commanding
            .hits
            .iter()
            .enumerate()
            .map(|(index, command)| {
                let name = SharedString::from(format!("/{}", command.name));
                let aliases = (!command.aliases.is_empty())
                    .then(|| SharedString::from(format!("({})", command.aliases.join(", "))));
                // One line each: the rest of a long one is cut off.
                let description = command.description.lines().next().unwrap_or_default().to_string();
                div()
                    .id(("command", index))
                    .px(px(8.))
                    .py(px(4.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(index == commanding.highlight, |row| row.bg(theme::bg_active()))
                    .hover(|style| style.bg(theme::bg_active()))
                    .child(
                        div()
                            .w(px(200.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(div().flex_none().child(name))
                            .children(aliases.map(|aliases| {
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_color(theme::text_faint())
                                    .child(aliases)
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(theme::text_muted())
                            .child(SharedString::from(description)),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.pick_command(index, true, window, cx);
                    }))
                    .into_any_element()
            })
            .collect();
        if commanding.hits.is_empty() {
            rows.push(hint("No command matches".into()));
        }
        // Claude Code lists its commands once it has started.
        if self.agent == Agent::Claude && self.commands.is_empty() && !matches!(self.state, State::Exited(_)) {
            rows.push(hint("Claude Code's commands are on their way\u{2026}".into()));
        }
        let max_height = (window.viewport_size().height - px(160.)).clamp(px(120.), px(340.));
        Some(
            div()
                .absolute()
                .bottom(relative(1.))
                .left_0()
                .child(
                    deferred(
                        anchored()
                            .anchor(Corner::BottomLeft)
                            .offset(point(px(0.), px(-6.)))
                            .snap_to_window_with_margin(px(8.))
                            .child(
                                div()
                                    .occlude()
                                    .w(px(560.))
                                    .max_h(max_height)
                                    .flex()
                                    .flex_col()
                                    .bg(theme::bg_sidebar())
                                    .border_1()
                                    .border_color(theme::border_strong())
                                    .rounded(px(8.))
                                    .shadow_lg()
                                    .font_family(theme::UI_FONT)
                                    .text_size(theme::ui_text_size())
                                    .line_height(relative(1.3))
                                    .text_color(theme::text())
                                    // A press in the list keeps the cursor in
                                    // the message box.
                                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                    })
                                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                        this.dismiss_command(cx);
                                    }))
                                    .child(
                                        div()
                                            .id("command-menu")
                                            .flex_shrink()
                                            .min_h_0()
                                            .overflow_y_scroll()
                                            .track_scroll(&self.command_scroll)
                                            .p(px(4.))
                                            .flex()
                                            .flex_col()
                                            .children(rows),
                                    ),
                            ),
                    )
                    .with_priority(1),
                )
                .into_any_element(),
        )
    }

    /// The files offered for the `@` mention being typed, opening upwards
    /// from above the message box at its left edge.
    fn render_mention_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mentioning = self.mention_menu(cx)?;
        let typed = mentioning.range.len() > 1;
        let hint = |text: &'static str| {
            div()
                .px(px(8.))
                .py(px(5.))
                .text_color(theme::text_faint())
                .child(text)
                .into_any_element()
        };
        let rows: Vec<AnyElement> = if !mentioning.hits.is_empty() {
            mentioning
                .hits
                .iter()
                .enumerate()
                .filter_map(|(index, &hit)| {
                    let file = self.files.get(hit)?;
                    let name = SharedString::from(file.name().to_string());
                    let folder = SharedString::from(file.folder().to_string());
                    Some(
                        div()
                            .id(("mention", index))
                            .px(px(8.))
                            .py(px(4.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .when(index == mentioning.highlight, |row| row.bg(theme::bg_active()))
                            .hover(|style| style.bg(theme::bg_active()))
                            .child(icon("file", px(13.), theme::text_faint()))
                            .child(div().flex_none().whitespace_nowrap().child(name))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_color(theme::text_faint())
                                    .child(folder),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.pick_mention(index, window, cx);
                            }))
                            .into_any_element(),
                    )
                })
                .collect()
        } else if !typed {
            vec![hint("Type to find a file")]
        } else if self.listing_files && self.files.is_empty() {
            vec![hint("Listing files\u{2026}")]
        } else {
            vec![hint("No file matches")]
        };
        Some(
            div()
                .absolute()
                .bottom(relative(1.))
                .left_0()
                .child(
                    deferred(
                        anchored()
                            .anchor(Corner::BottomLeft)
                            .offset(point(px(0.), px(-6.)))
                            .snap_to_window_with_margin(px(8.))
                            .child(
                                div()
                                    .occlude()
                                    .w(px(420.))
                                    .p(px(4.))
                                    .flex()
                                    .flex_col()
                                    .bg(theme::bg_sidebar())
                                    .border_1()
                                    .border_color(theme::border_strong())
                                    .rounded(px(8.))
                                    .shadow_lg()
                                    .font_family(theme::UI_FONT)
                                    .text_size(theme::ui_text_size())
                                    .line_height(relative(1.3))
                                    .text_color(theme::text())
                                    // A press in the list keeps the cursor in
                                    // the message box.
                                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                    })
                                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                        this.dismiss_mention(cx);
                                    }))
                                    .children(rows),
                            ),
                    )
                    .with_priority(1),
                )
                .into_any_element(),
        )
    }

    /// The button in the message box that names the model the chat runs on
    /// and opens the list of the others, with its width. Nothing until a
    /// model is known.
    fn render_model_picker(&self, window: &Window, cx: &mut Context<Self>) -> Option<(f32, AnyElement)> {
        let known = cx.try_global::<Catalog>().is_some_and(|catalog| {
            let catalog = catalog.on(self.remote.as_ref());
            AGENTS.iter().any(|&agent| !catalog.models(agent).is_empty())
        });
        if !known && self.model.is_none() {
            return None;
        }
        let current = self.current_model(cx).map(|model| model.name.clone());
        let label: SharedString = match (current, &self.model) {
            (Some(name), _) => name.into(),
            (None, Some(running)) => running.clone().into(),
            (None, None) => "Model".into(),
        };
        // How hard it thinks follows the name, fainter.
        let effort: Option<SharedString> = self
            .current_effort(cx)
            .map(|effort| transcript::effort_name(&effort).into());
        let text_size = px(style::SMALL_TEXT);
        let measure = |text: &SharedString| {
            let run = TextRun {
                len: text.len(),
                font: gpui::font(theme::UI_FONT),
                color: theme::text_muted().into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window.text_system().shape_line(text.clone(), text_size, &[run], None);
            // Measured at the scale; the sums below are at the normal size.
            f32::from(shaped.width) / scale::get()
        };
        let text_width = measure(&label) + effort.as_ref().map_or(0., |effort| measure(effort) + 5.);
        // Padding, the gap and the arrow either side of the name.
        let width = (text_width + 25.).ceil();
        let button = div()
            .id("model")
            .h(px(24.))
            .w(px(width))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(3.))
            .rounded(px(style::BUTTON_RADIUS))
            .cursor_pointer()
            .text_size(text_size)
            .line_height(px(16.))
            .text_color(theme::text_muted())
            .when(self.model_menu, |button| button.bg(theme::bg_active()))
            .hover(|style| style.bg(theme::bg_hover()).text_color(theme::text()))
            .child(div().flex_none().whitespace_nowrap().child(label))
            .children(effort.map(|effort| {
                div()
                    .flex_none()
                    .ml(px(2.))
                    .whitespace_nowrap()
                    .text_color(theme::text_faint())
                    .child(effort)
            }))
            .child(icon("chevron-down", px(10.), theme::text_faint()))
            .on_hover(cx.listener(|this, hovered: &bool, _, _| this.model_button_hovered = *hovered))
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_model_menu(cx);
            }));
        Some((width, button.into_any_element()))
    }

    /// The list of models, Claude Code's and then Codex's, opening upwards
    /// from above the message box at its right edge.
    fn render_model_menu(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let current = self.current_model(cx).map(|model| model.id.clone());
        let begun = self.begun();
        let catalog = cx
            .try_global::<Catalog>()
            .map(|catalog| catalog.on(self.remote.as_ref()));
        let notes: Vec<(Agent, Option<&'static str>)> = AGENTS
            .iter()
            .map(|&agent| {
                let offer = catalog.map_or(&Offer::Unknown, |catalog| catalog.offer(agent));
                let note = match offer {
                    Offer::Known(_) if agent != self.agent && begun => Some("Opens a new chat"),
                    Offer::Known(_) => None,
                    Offer::Unavailable => Some("Not available"),
                    Offer::Unknown | Offer::Asking => Some("Loading\u{2026}"),
                };
                (agent, note)
            })
            .collect();
        let rows: Vec<AnyElement> = self
            .menu_rows(cx)
            .into_iter()
            .enumerate()
            .map(|(index, menu_row)| {
                let highlighted = self.model_highlight.as_ref() == Some(&menu_row);
                match menu_row {
                    MenuRow::Heading(agent) => {
                        let note = notes.iter().find(|(other, _)| *other == agent).and_then(|(_, note)| *note);
                        let name = match agent {
                            Agent::Claude => "Claude Code",
                            Agent::Codex => "Codex",
                        };
                        div()
                            .id(("model-heading", index))
                            .px(px(8.))
                            .pt(px(if index == 0 { 4. } else { 10. }))
                            .pb(px(3.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(style::SMALL_TEXT - 0.5))
                            .line_height(px(16.))
                            .text_color(theme::text_faint())
                            .child(
                                div()
                                    .flex_none()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text_muted())
                                    .child(name),
                            )
                            .child(div().flex_1())
                            .children(note)
                            .into_any_element()
                    }
                    MenuRow::Model(agent, model) => {
                        let chosen = agent == self.agent && current.as_deref() == Some(model.id.as_str());
                        let name = model.name.clone();
                        let description = model.description.clone();
                        div()
                            .id(("model-row", index))
                            .px(px(8.))
                            .py(px(5.))
                            .flex()
                            .items_start()
                            .gap(px(8.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .when(highlighted, |row| row.bg(theme::bg_active()))
                            .hover(|style| style.bg(theme::bg_active()))
                            .child(
                                div()
                                    .w(px(13.))
                                    .h(px(18.))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .when(chosen, |mark| mark.child(icon("check", px(13.), theme::accent()))),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(div().line_height(px(18.)).child(SharedString::from(name)))
                                    .when(!description.is_empty(), |text| {
                                        text.child(
                                            div()
                                                .text_size(px(style::SMALL_TEXT - 0.5))
                                                .line_height(px(16.))
                                                .text_color(theme::text_faint())
                                                .child(SharedString::from(description)),
                                        )
                                    }),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.pick_model(agent, model.clone(), cx);
                            }))
                            .into_any_element()
                    }
                    MenuRow::More(agent) => {
                        let open = self.more_models.contains(&agent);
                        div()
                            .id(("more-models", index))
                            .h(px(26.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .text_color(theme::text_muted())
                            .when(highlighted, |row| row.bg(theme::bg_active()))
                            .hover(|style| style.bg(theme::bg_active()))
                            .child(icon(
                                if open { "chevron-down" } else { "chevron-right" },
                                px(13.),
                                theme::text_faint(),
                            ))
                            .child("Older models")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_more_models(agent, cx);
                            }))
                            .into_any_element()
                    }
                }
            })
            .collect();
        // A list longer than the window scrolls instead of running off it;
        // how hard the model thinks stays in sight below it.
        let max_height = (window.viewport_size().height - px(120.)).max(px(160.));
        div()
            .absolute()
            .bottom(relative(1.))
            .right_0()
            .child(
                deferred(
                    anchored()
                        .anchor(Corner::BottomRight)
                        .offset(point(px(0.), px(-6.)))
                        .snap_to_window_with_margin(px(8.))
                        .child(
                            div()
                                .occlude()
                                .w(px(300.))
                                .max_h(max_height)
                                .flex()
                                .flex_col()
                                .bg(theme::bg_sidebar())
                                .border_1()
                                .border_color(theme::border_strong())
                                .rounded(px(8.))
                                .shadow_lg()
                                .font_family(theme::UI_FONT)
                                .text_size(theme::ui_text_size())
                                .line_height(relative(1.3))
                                .text_color(theme::text())
                                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                })
                                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                    // A press on the button toggles the list itself.
                                    if !this.model_button_hovered {
                                        this.close_model_menu(cx);
                                    }
                                }))
                                .child(
                                    div()
                                        .id("model-menu")
                                        .flex_shrink()
                                        .min_h_0()
                                        .overflow_y_scroll()
                                        .track_scroll(&self.model_scroll)
                                        .p(px(4.))
                                        .flex()
                                        .flex_col()
                                        .children(rows),
                                )
                                .children(self.render_effort_picker(cx)),
                        ),
                )
                .with_priority(1),
            )
            .into_any_element()
    }

    /// How hard the model the chat runs on thinks, as a row of the levels
    /// it has, at the foot of the list of models. Picking one leaves the
    /// list open. Nothing for a model with no levels.
    fn render_effort_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let levels = self.current_model(cx)?.efforts.clone();
        if levels.is_empty() {
            return None;
        }
        let current = self.current_effort(cx);
        let segments = levels.into_iter().enumerate().map(|(index, level)| {
            let selected = current.as_deref() == Some(level.as_str());
            div()
                .id(("thinking", index))
                .flex_grow()
                .h(px(22.))
                .px(px(4.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .whitespace_nowrap()
                .cursor_pointer()
                .map(|segment| {
                    if selected {
                        segment.bg(style::alpha(theme::accent(), 0.14)).text_color(theme::accent())
                    } else {
                        segment
                            .text_color(theme::text_muted())
                            .hover(|style| style.bg(theme::bg_hover()).text_color(theme::text()))
                    }
                })
                .child(SharedString::from(transcript::effort_name(&level)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.pick_effort(level.clone(), cx);
                }))
        });
        Some(
            div()
                .flex_none()
                .px(px(8.))
                .pt(px(6.))
                .pb(px(8.))
                .border_t_1()
                .border_color(theme::border())
                .flex()
                .flex_col()
                .gap(px(5.))
                .child(
                    div()
                        .text_size(px(style::SMALL_TEXT - 0.5))
                        .line_height(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_muted())
                        .child("Thinking"),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(2.))
                        .p(px(2.))
                        .rounded(px(6.))
                        .bg(style::surface())
                        .border_1()
                        .border_color(style::edge())
                        .text_size(px(style::SMALL_TEXT))
                        .line_height(px(16.))
                        .children(segments),
                )
                .into_any_element(),
        )
    }
}

impl Render for AgentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.refocus) {
            window.focus(&self.composer.focus_handle(cx));
        }
        if self.scale != scale::get() {
            self.rescale();
        }
        self.sync_find(None, cx);
        if let Some(find) = &mut self.find {
            find.reveal_current(&self.list, &self.selection, cx);
        }
        // The text is about to say where it is drawn this time.
        self.selection.begin_frame();
        let changed_files = self.render_changed_files(cx);
        let composer = self.render_composer(window, cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg_app())
            .font_family(theme::UI_FONT)
            .text_size(px(style::TEXT_SIZE))
            .line_height(relative(1.55))
            .text_color(theme::text())
            .key_context("AgentView")
            .on_action(cx.listener(|this, _: &Interrupt, _, cx| this.stop(cx)))
            .on_action(cx.listener(|this, _: &PreviousPrompt, _, cx| this.jump_to_prompt(true, cx)))
            .on_action(cx.listener(|this, _: &NextPrompt, _, cx| this.jump_to_prompt(false, cx)))
            // `Ctrl-C` in a text box with nothing selected comes here.
            .on_action(cx.listener(|this, _: &text_input::Copy, _, cx| this.copy_nothing(cx)))
            // A click anywhere else in the page, round the message box or on
            // the files it changed, puts the cursor in the message box too.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !window.default_prevented() {
                        window.focus(&this.composer.focus_handle(cx));
                        window.prevent_default();
                    }
                }),
            )
            .on_drop(cx.listener(|this, dragged: &DraggedPath, window, cx| {
                let path = dragged.path.clone();
                this.drop_paths(&[path], window, cx)
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                let paths = paths.paths().to_vec();
                this.drop_paths(&paths, window, cx);
            }))
            // What is held over the page, to be dropped on it, lights it up.
            .drag_over::<DraggedPath>(|style, _, _, _| style.bg(theme::bg_hover()))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(theme::bg_hover()))
            // Leave room for the bar so it never covers the first result.
            .when(self.find.is_some(), |root| {
                root.child(
                    div()
                        .flex_none()
                        .flex()
                        .justify_end()
                        .px(px(10.))
                        .py(px(6.))
                        .child(self.find_bar.clone()),
                )
            })
            .child(
                div()
                    .id("agent-transcript")
                    .key_context("AgentTranscript")
                    .track_focus(&self.focus_handle)
                    .on_action(cx.listener(Self::copy))
                    .flex_1()
                    .min_h_0()
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                    .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
                    .on_mouse_move(cx.listener(Self::on_mouse_move))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
                    .relative()
                    .child(
                        gpui::list(
                            self.list.clone(),
                            cx.processor(|this, index: usize, _window, cx| this.render_row(index, cx)),
                        )
                        .size_full(),
                    )
                    .child(self.scrollbar.render()),
            )
            .child(
                // A plain block, which settles the box's width before it
                // measures its height: the text wraps where it is drawn,
                // and the box grows to fit.
                div().w_full().child(
                    // A set width that gives way to a narrower pane, centered.
                    // Full width held to a maximum instead leaves the box, in
                    // a pane wider than that, measured with no width at all,
                    // so a long message never wraps. Centered in a flex column
                    // instead, its height is measured at the set width: too
                    // few rows for a narrower pane, and its bottom runs off the
                    // window. Centered in a row, it shrinks to its placeholder.
                    div()
                        .w(px(CONTENT_WIDTH + 24.))
                        .max_w_full()
                        .mx_auto()
                        .flex()
                        .flex_col()
                        .children(changed_files)
                        .child(composer),
                ),
            )
    }
}

/// Finds the agent, reads the chat's history if it has one to show, and
/// starts the agent. Blocking.
fn prepare(
    agent: Agent,
    remote: Option<(&SshTarget, &str)>,
    cwd: &Path,
    resume: Option<&str>,
    wants_history: bool,
    extras: claude::Extras,
) -> Started {
    let program = agent.command();
    let label = product(agent);
    if let Some((machine, key)) = remote {
        return prepare_remote(agent, machine, key, cwd, resume, wants_history, extras);
    }
    let mut launch = process::locate(program).ok_or_else(|| {
        format!("{label} isn't installed, or isn't on your PATH. Install the `{program}` command and restart.")
    })?;
    let history = match (agent, resume, wants_history) {
        (Agent::Claude, Some(chat), true) => {
            claude::log_path(chat).map(|path| claude::history(&path, cwd))
        }
        _ => None,
    };
    if agent == Agent::Claude {
        // Keeps the files as they were before each message, so changing an
        // earlier message can put them back. Claude Code started by its
        // own SDK asks for the same.
        launch
            .env
            .push(("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING".into(), "true".into()));
    }
    let args = match agent {
        Agent::Claude => claude::arguments(resume, extras),
        Agent::Codex => codex::arguments(),
    };
    let cwd = if cwd.is_dir() {
        cwd.to_path_buf()
    } else {
        crate::links::home_dir().unwrap_or_else(|| PathBuf::from("/"))
    };
    let (process, receiver) = Process::spawn(&launch, &args, &cwd)
        .map_err(|error| format!("Couldn't start {label}: {error}"))?;
    Ok(Start {
        process,
        receiver,
        history,
        arrival: None,
    })
}

/// Starts the agent on another machine, in `cwd` there or else in the home
/// folder there, and reads the chat's history from the log kept there.
/// `key` names the chat there, so an agent of it left running is stopped
/// first. Blocking: it takes as long as connecting does.
fn prepare_remote(
    agent: Agent,
    machine: &SshTarget,
    key: &str,
    cwd: &Path,
    resume: Option<&str>,
    wants_history: bool,
    extras: claude::Extras,
) -> Started {
    let program = agent.command();
    let args = match agent {
        // Chrome is on this machine, out of reach of an agent on that one.
        Agent::Claude => claude::arguments(resume, claude::Extras { chrome: false, ..extras }),
        Agent::Codex => codex::arguments(),
    };
    // As on this machine: Claude Code keeps the files as they were before
    // each message, and its log is where its history is read from; Codex
    // is asked for its own.
    let (env, log_of): (&[(&str, &str)], _) = match agent {
        Agent::Claude => (
            &[("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "true")],
            resume.filter(|_| wants_history),
        ),
        Agent::Codex => (&[], None),
    };
    let start = remote::Start {
        program,
        args: &args,
        env,
        dir: (!cwd.as_os_str().is_empty()).then_some(cwd),
        log_of,
        key: Some(key),
    };
    let (process, receiver, mut arrival) = remote::start(machine, &start)
        .map_err(|failure| failure.message(product(agent), program, machine.destination()))?;
    let history = arrival.log.take().map(|(text, cut)| {
        claude::history_of(&text, cut, arrival.dir.as_deref().unwrap_or(cwd))
    });
    Ok(Start {
        process,
        receiver,
        history,
        arrival: Some(arrival),
    })
}

/// An agent's name in full.
fn product(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "Claude Code",
        Agent::Codex => "Codex",
    }
}

/// Whether the end of what an agent wrote on its way out says it is not
/// signed in.
fn not_signed_in(errors: &str) -> bool {
    let lower = remote::last_said(errors).to_lowercase();
    lower.contains("not logged in") || lower.contains("401") || lower.contains("login")
}

/// Says why an agent stopped, from the end of what it wrote on its way out.
fn exit_message(agent: Agent, errors: &str) -> String {
    let last = remote::last_said(errors);
    let last = last.as_str();
    if not_signed_in(errors) {
        // The way to sign in is offered beside it.
        return format!("{} isn't signed in.", agent.label());
    }
    if last.is_empty() {
        format!("{} stopped unexpectedly.", agent.label())
    } else {
        format!("{} stopped: {}", agent.label(), truncate(last, 300))
    }
}

// ---- small pieces of drawing ---------------------------------------------------

/// A row of the conversation, kept to a readable width in the middle.
fn centered(body: AnyElement) -> AnyElement {
    div()
        .w_full()
        .flex()
        .justify_center()
        .px(px(20.))
        .child(div().w_full().max_w(px(CONTENT_WIDTH)).child(body))
        .into_any_element()
}

/// How full the chat's context is, as a ring in the message box's corner
/// that fills as it is used up; pointing at it gives the exact counts.
fn render_context(tokens: u64, window: Option<u64>, chat: WeakEntity<AgentView>) -> AnyElement {
    let used = window
        .filter(|window| *window > 0)
        .map(|window| (tokens as f32 / window as f32).clamp(0., 1.));
    let color = match used {
        Some(used) if used >= 0.9 => theme::red(),
        Some(used) if used >= 0.75 => theme::yellow(),
        _ => theme::text_muted(),
    };
    let track = style::edge();
    div()
        .id("context")
        .size(px(24.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(style::BUTTON_RADIUS))
        .hover(|style| style.bg(theme::bg_hover()))
        .tooltip(move |_, cx| {
            let chat = chat.clone();
            cx.new(|_| ContextTip { chat }).into()
        })
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let stroke = px(2.);
                    let radius = (bounds.size.width.min(bounds.size.height) - stroke) / 2.;
                    let center = bounds.center();
                    let top = point(center.x, center.y - radius);
                    let radii = point(radius, radius);
                    let mut ring = PathBuilder::stroke(stroke);
                    ring.move_to(top);
                    ring.arc_to(radii, px(0.), false, true, point(center.x, center.y + radius));
                    ring.arc_to(radii, px(0.), false, true, top);
                    if let Ok(path) = ring.build() {
                        window.paint_path(path, track);
                    }
                    let Some(used) = used.filter(|used| *used > 0.) else {
                        return;
                    };
                    // Clockwise from the top, as a clock's hand goes.
                    let angle = used.min(0.9999) * std::f32::consts::TAU;
                    let end = point(
                        center.x + radius * angle.sin(),
                        center.y - radius * angle.cos(),
                    );
                    let mut arc = PathBuilder::stroke(stroke);
                    arc.move_to(top);
                    arc.arc_to(radii, px(0.), angle > std::f32::consts::PI, true, end);
                    if let Ok(path) = arc.build() {
                        window.paint_path(path, color);
                    }
                },
            )
            .size(px(14.)),
        )
        .into_any_element()
}

/// The button that stops the agent, while it works.
fn render_stop(cx: &mut Context<AgentView>) -> AnyElement {
    div()
        .id("stop")
        .size(px(24.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(style::BUTTON_RADIUS))
        .cursor_pointer()
        .bg(style::inset())
        .border_1()
        .border_color(style::edge())
        .hover(|style| style.border_color(theme::border_strong()))
        .child(icon("stop", px(10.), theme::text()))
        .tooltip(|_, cx| {
            let keys = keys("Esc or ⌃C", "Esc or Ctrl+C");
            cx.new(|_| TextTip(format!("Stop · {keys}").into())).into()
        })
        .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
        .into_any_element()
}

/// A tooltip holding a line of text.
pub struct TextTip(pub SharedString);

impl Render for TextTip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .mb(px(6.))
            .px(px(9.))
            .py(px(5.))
            .rounded(px(style::RADIUS))
            .bg(style::surface())
            .border_1()
            .border_color(style::edge())
            .font_family(theme::UI_FONT)
            .text_size(px(style::SMALL_TEXT))
            .text_color(theme::text())
            .child(style::brushed_all(style::RADIUS - 1.))
            .child(self.0.clone())
    }
}

/// What pointing at the context ring shows: the chat's counts as they are
/// each time it is drawn, so they keep up while the agent works.
struct ContextTip {
    chat: WeakEntity<AgentView>,
}

impl Render for ContextTip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (tokens, window) = self
            .chat
            .upgrade()
            .and_then(|chat| chat.read(cx).usage)
            .unwrap_or((0, None));
        let (used, left) = match window.filter(|window| *window > 0) {
            Some(window) => (
                format!("{} of {} tokens used", grouped(tokens), grouped(window)),
                format!(
                    "{} left, {}% of the context",
                    grouped(window.saturating_sub(tokens)),
                    percent_left(tokens, window)
                ),
            ),
            None => (
                format!("{} tokens used", grouped(tokens)),
                "The context's size comes with the next reply".to_string(),
            ),
        };
        div()
            .relative()
            .mb(px(6.))
            .px(px(10.))
            .py(px(7.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .rounded(px(style::RADIUS))
            .bg(style::surface())
            .border_1()
            .border_color(style::edge())
            .font_family(theme::UI_FONT)
            .text_size(px(style::SMALL_TEXT))
            .line_height(relative(1.45))
            .child(style::brushed_all(style::RADIUS - 1.))
            .child(div().text_color(theme::text()).child(used))
            .child(div().text_color(theme::text_muted()).child(left))
    }
}

/// `1234567` as `1,234,567`.
fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// How much of a window of `window` tokens is left with `tokens` in it, in
/// whole percent: rounded down, so a full window never shows as 1% left.
fn percent_left(tokens: u64, window: u64) -> u64 {
    window.saturating_sub(tokens) * 100 / window.max(1)
}

/// A raised card that holds a tool's work.
fn card(id: (&'static str, usize)) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .relative()
        .w_full()
        .mt(px(6.))
        .mb(px(2.))
        .flex()
        .flex_col()
        .rounded(px(style::RADIUS))
        .border_1()
        .border_color(style::edge())
        .bg(style::inset())
        .overflow_hidden()
}

/// Text that gently pulses while what it names is under way.
fn shimmer(element: gpui::Div, id: (&'static str, usize)) -> impl IntoElement {
    element.with_animation(
        id,
        Animation::new(Duration::from_millis(1500))
            .repeat()
            .with_easing(pulsating_between(0.35, 1.)),
        |element, delta| element.opacity(delta),
    )
}

fn working_line(id: &'static str, label: &str) -> AnyElement {
    div()
        .pt(px(10.))
        .flex()
        .items_center()
        .gap(px(7.))
        .text_size(px(style::SMALL_TEXT + 0.5))
        .text_color(theme::text_muted())
        .child(shimmer(
            div()
                .size(px(7.))
                .rounded_full()
                .bg(theme::accent()),
            (id, 0),
        ))
        .child(shimmer(div().child(SharedString::from(format!("{label}…"))), (id, 1)))
        .into_any_element()
}

/// Lines added and removed, as Cursor shows them: `+12 −3`.
fn counts(added: usize, removed: usize) -> impl IntoElement {
    div()
        .flex_none()
        .flex()
        .gap(px(5.))
        .font_family(theme::MONO_FONT)
        .text_size(px(style::CODE_TEXT - 0.5))
        .when(added > 0, |row| {
            row.child(div().text_color(theme::green()).child(SharedString::from(format!("+{added}"))))
        })
        .when(removed > 0, |row| {
            row.child(div().text_color(theme::red()).child(SharedString::from(format!("−{removed}"))))
        })
}

fn output_box(output: &str, max_height: Option<gpui::Pixels>, id: (&'static str, usize)) -> AnyElement {
    div()
        .id(id)
        .w_full()
        .when_some(max_height, |output, height| output.max_h(height))
        .overflow_y_scroll()
        .px(px(12.))
        .py(px(8.))
        .bg(theme::bg_input())
        .font_family(theme::MONO_FONT)
        .text_size(px(style::CODE_TEXT - 0.5))
        .line_height(px(17.))
        .text_color(theme::text_muted())
        .child(SharedString::from(clip_lines(output.trim_end(), 400)))
        .into_any_element()
}

fn button(id: impl Into<gpui::ElementId>, label: String, selected: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(26.))
        .px(px(11.))
        .flex()
        .items_center()
        .rounded(px(style::BUTTON_RADIUS))
        .border_1()
        .border_color(if selected {
            theme::accent()
        } else {
            style::edge()
        })
        .bg(if selected {
            style::alpha(theme::accent(), 0.1)
        } else {
            style::surface()
        })
        .text_size(px(style::SMALL_TEXT + 0.5))
        .text_color(if selected {
            theme::accent()
        } else {
            theme::text()
        })
        .cursor_pointer()
        .hover(|style| style.border_color(theme::accent()))
        .child(SharedString::from(label))
}

fn primary_button(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>, enabled: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(26.))
        .px(px(12.))
        .flex()
        .items_center()
        .rounded(px(style::BUTTON_RADIUS))
        .border_1()
        .when(enabled, |button| {
            button
                .bg(theme::accent())
                .border_color(style::mix(theme::accent(), gpui::black().into(), 0.15))
                .text_color(style::on_accent())
                .cursor_pointer()
                .hover(|hovered| hovered.bg(style::mix(theme::accent(), gpui::white().into(), 0.1)))
        })
        .when(!enabled, |button| {
            button
                .bg(style::inset())
                .border_color(style::edge())
                .text_color(theme::text_faint())
        })
        .text_size(px(style::SMALL_TEXT + 0.5))
        .font_weight(FontWeight::MEDIUM)
        .child(label.into())
}

fn render_todos(tool: &Tool) -> AnyElement {
    let done = tool
        .todos
        .iter()
        .filter(|todo| todo.state == TodoState::Done)
        .count();
    let rows: Vec<AnyElement> = tool
        .todos
        .iter()
        .map(|todo| {
            let (glyph, color, text_color) = match todo.state {
                TodoState::Done => ("circle-check", theme::green(), theme::text_faint()),
                TodoState::Active => ("circle-dot", theme::accent(), theme::text()),
                TodoState::Pending => ("circle", theme::text_faint(), theme::text_muted()),
            };
            div()
                .min_h(px(22.))
                .flex()
                .items_start()
                .gap(px(8.))
                .child(div().pt(px(3.)).child(icon(glyph, px(13.), color)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(text_color)
                        .when(todo.state == TodoState::Done, |text| text.line_through())
                        .when(todo.state == TodoState::Active, |text| text.font_weight(FontWeight::MEDIUM))
                        .child(SharedString::from(todo.text.clone())),
                )
                .into_any_element()
        })
        .collect();
    card(("todos", tool.id.len()))
        .child(
            div()
                .relative()
                .h(px(30.))
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(7.))
                .bg(style::surface())
                .child(style::brushed_top(style::RADIUS - 1.))
                .border_b_1()
                .border_color(style::edge())
                .text_size(px(style::SMALL_TEXT + 0.5))
                .child(icon("checklist", px(13.), theme::text_muted()))
                .child(div().text_color(theme::text_muted()).child("To-dos"))
                .child(
                    div()
                        .text_color(theme::text_faint())
                        .child(SharedString::from(format!("{done} of {} done", tool.todos.len()))),
                ),
        )
        .child(
            div()
                .px(px(12.))
                .py(px(7.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .text_size(px(style::SMALL_TEXT + 0.5))
                .children(rows),
        )
        .into_any_element()
}

fn render_notice(error: bool, text: selection::Selectable) -> AnyElement {
    if error {
        return div()
            .w_full()
            .pt(px(8.))
            .child(
                div()
                    .w_full()
                    .px(px(12.))
                    .py(px(8.))
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .rounded(px(style::RADIUS))
                    .bg(style::alpha(theme::red(), 0.08))
                    .border_1()
                    .border_color(style::alpha(theme::red(), 0.35))
                    .text_size(px(style::SMALL_TEXT + 0.5))
                    .text_color(theme::text())
                    .child(div().pt(px(3.)).child(icon("circle-alert", px(13.), theme::red())))
                    .child(div().flex_1().min_w_0().child(text)),
            )
            .into_any_element();
    }
    div()
        .w_full()
        .pt(px(10.))
        .pb(px(4.))
        .flex()
        .items_center()
        .gap(px(10.))
        .text_size(px(style::SMALL_TEXT))
        .text_color(theme::text_faint())
        .child(div().flex_1().h(px(1.)).bg(theme::border()))
        .child(text)
        .child(div().flex_1().h(px(1.)).bg(theme::border()))
        .into_any_element()
}

fn render_turn_end(end: &TurnEnd) -> AnyElement {
    let mut parts = Vec::new();
    if end.stopped {
        parts.push("Stopped".to_string());
    }
    if let Some(seconds) = end.seconds {
        parts.push(format!("Worked for {}", duration(seconds)));
    }
    if let Some(cost) = end.cost.filter(|cost| *cost > 0.) {
        parts.push(format!("${cost:.2}"));
    }
    div()
        .w_full()
        .pt(px(8.))
        .pb(px(2.))
        .flex()
        .items_center()
        .gap(px(6.))
        .text_size(px(style::SMALL_TEXT - 0.5))
        .text_color(theme::text_faint())
        .child(SharedString::from(parts.join(" · ")))
        .into_any_element()
}

fn tool_icon(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "eye",
        ToolKind::Edit => "pencil",
        ToolKind::Create => "file-plus",
        ToolKind::Delete => "trash",
        ToolKind::Command => "terminal",
        ToolKind::Search => "search",
        ToolKind::List => "folder",
        ToolKind::Fetch | ToolKind::WebSearch => "globe",
        ToolKind::Task => "sparkle",
        ToolKind::Todo | ToolKind::Plan => "checklist",
        ToolKind::Question => "chat",
        ToolKind::Open => "file",
        ToolKind::Mcp => "plug",
        ToolKind::Other => "tool",
    }
}

fn tool_tint(tool: &Tool) -> gpui::Rgba {
    match tool.status {
        ToolStatus::Failed => theme::red(),
        _ => match tool.kind {
            ToolKind::Edit | ToolKind::Create => theme::accent(),
            ToolKind::Delete => theme::red(),
            _ => theme::text_faint(),
        },
    }
}

/// What the agent said a command is for, if it said.
fn command_description(tool: &Tool) -> Option<&str> {
    Some(tool.detail.as_str()).filter(|detail| !detail.is_empty() && command_exit(tool).is_none())
}

/// How a command that failed ended, as "exit 101", when that is what is
/// known of it rather than what it was for.
fn command_exit(tool: &Tool) -> Option<&str> {
    Some(tool.detail.as_str()).filter(|detail| detail.starts_with("exit"))
}

/// The line of the file, as it is after the change, that row `row` of a
/// change shows: a removed line's place is where what replaced it starts,
/// or else just past the line before it. `None` where the change does not
/// say, as for a change not yet made, whose lines are not numbered.
fn line_in_new_file(lines: &[transcript::DiffLine], row: usize) -> Option<u32> {
    let kept = |line: &transcript::DiffLine| matches!(line.kind, LineKind::Added | LineKind::Context);
    match lines.get(row)?.kind {
        LineKind::Added | LineKind::Context => lines[row].number,
        LineKind::Gap => None,
        LineKind::Removed => {
            let hunk = |line: &&transcript::DiffLine| line.kind != LineKind::Gap;
            let after = lines[row..].iter().take_while(hunk).find(|line| kept(line));
            let before = || {
                lines[..row]
                    .iter()
                    .rev()
                    .take_while(hunk)
                    .find(|line| kept(line))
                    .and_then(|line| line.number)
                    .map(|number| number + 1)
            };
            match after {
                Some(line) => line.number,
                None => before(),
            }
        }
    }
}

/// A path's file name, and the folder it is in.
fn split_path(shown: &str) -> (String, String) {
    match shown.rsplit_once(['/', '\\']) {
        Some((folder, name)) => (name.to_string(), folder.to_string()),
        None => (shown.to_string(), String::new()),
    }
}

fn duration(seconds: f64) -> String {
    let seconds = seconds.round() as u64;
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
    }
}

fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.to_string(),
    }
}

fn one_line(text: &str) -> String {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default().to_string();
    if lines.next().is_some() {
        format!("{first} …")
    } else {
        first
    }
}

/// At most `max` lines of `text`, saying how many more there were.
fn clip_lines(text: &str, max: usize) -> String {
    let count = text.lines().count();
    if count <= max {
        return text.to_string();
    }
    let mut kept: Vec<&str> = text.lines().take(max).collect();
    let more = format!("… {} more lines", count - max);
    kept.push(&more);
    kept.join("\n")
}

fn last_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_clipped_with_a_count() {
        assert_eq!(clip_lines("a\nb\nc", 2), "a\nb\n… 1 more lines");
        assert_eq!(clip_lines("a\nb", 2), "a\nb");
        assert_eq!(last_lines("1\n2\n3\n", 2), "2\n3");
        assert_eq!(one_line("cargo build\n--release"), "cargo build …");
        assert_eq!(truncate("abcdef", 3), "abc…");
    }

    #[test]
    fn jumps_to_the_nearest_message_above_or_below_the_view() {
        let prompts = [0, 4, 9];
        // From the top of row 4, one of the messages: up to the one before,
        // down to the one after.
        assert_eq!(prompt_to_jump_to(&prompts, 4, false, true), Some(0));
        assert_eq!(prompt_to_jump_to(&prompts, 4, false, false), Some(9));
        // Partway down it, up brings its own top back into view.
        assert_eq!(prompt_to_jump_to(&prompts, 4, true, true), Some(4));
        assert_eq!(prompt_to_jump_to(&prompts, 4, true, false), Some(9));
        // In a reply, the messages either side of it.
        assert_eq!(prompt_to_jump_to(&prompts, 6, true, true), Some(4));
        assert_eq!(prompt_to_jump_to(&prompts, 6, false, false), Some(9));
        // Nothing beyond the first or the last.
        assert_eq!(prompt_to_jump_to(&prompts, 0, false, true), None);
        assert_eq!(prompt_to_jump_to(&prompts, 9, true, false), None);
        assert_eq!(prompt_to_jump_to(&[], 3, true, true), None);
    }

    #[test]
    fn a_click_on_a_changed_line_opens_the_file_where_it_now_is() {
        // Lines 4–6 as the file was, 4–5 as it is: `b` and `c` became `x`.
        let diff = transcript::FileDiff::hunks([(4, 4, vec![" a", "-b", "-c", "+x", " d"])]);
        let rows: Vec<_> = (0..diff.lines.len())
            .map(|row| line_in_new_file(&diff.lines, row))
            .collect();
        assert_eq!(rows, [Some(4), Some(5), Some(5), Some(5), Some(6)]);
        // Lines taken out with nothing put in their place: just past the
        // line before them; and gaps between pieces of a change go nowhere.
        let diff = transcript::FileDiff::hunks([(1, 1, vec![" a", "-b"]), (9, 8, vec!["-z"])]);
        let rows: Vec<_> = (0..diff.lines.len())
            .map(|row| line_in_new_file(&diff.lines, row))
            .collect();
        assert_eq!(rows, [Some(1), Some(2), None, None]);
        // A change not yet made has no line numbers to go to.
        let diff = transcript::FileDiff::between("a\nb\n", "a\nc\n");
        assert!((0..diff.lines.len()).all(|row| line_in_new_file(&diff.lines, row).is_none()));
    }

    #[test]
    fn only_slash_new_starts_over() {
        assert!(is_new_command("/new"));
        assert!(is_new_command("  /new \n"));
        // The agents' own names for it.
        assert!(is_new_command("/clear"));
        assert!(is_new_command("/reset"));
        assert!(!is_new_command("/clear the cache"));
        assert!(!is_new_command("/news"));
        assert!(!is_new_command("/new tests for the parser"));
        assert!(!is_new_command("start a /new chat"));
    }

    #[test]
    fn a_commands_detail_is_what_it_is_for_or_how_it_ended() {
        let command = |detail: &str| Tool::new("c", ToolKind::Command, "Bash").with_detail(detail);
        let described = command("Run the tests");
        assert_eq!(command_description(&described), Some("Run the tests"));
        assert_eq!(command_exit(&described), None);
        let failed = command("exit 101");
        assert_eq!(command_description(&failed), None);
        assert_eq!(command_exit(&failed), Some("exit 101"));
        let bare = command("");
        assert_eq!(command_description(&bare), None);
        assert_eq!(command_exit(&bare), None);
    }

    #[test]
    fn paths_split_into_name_and_folder() {
        assert_eq!(split_path("src/agent/view.rs"), ("view.rs".into(), "src/agent".into()));
        assert_eq!(split_path("README.md"), ("README.md".into(), String::new()));
    }

    #[test]
    fn message_ids_are_random_uuids() {
        let id = new_message_id();
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(parts.iter().map(|part| part.len()).collect::<Vec<_>>(), [8, 4, 4, 4, 12]);
        assert!(parts[2].starts_with('4'), "{id}");
        assert!("89ab".contains(&parts[3][..1]), "{id}");
        let many: HashSet<String> = (0..1000).map(|_| new_message_id()).collect();
        assert_eq!(many.len(), 1000);
    }

    #[test]
    fn token_counts_read_naturally() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(38_214), "38,214");
        assert_eq!(grouped(1_000_000), "1,000,000");
        assert_eq!(percent_left(38_214, 1_000_000), 96);
        assert_eq!(percent_left(199_999, 200_000), 0);
        assert_eq!(percent_left(250_000, 200_000), 0);
        assert_eq!(percent_left(0, 0), 0);
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(duration(4.2), "4s");
        assert_eq!(duration(125.), "2m 5s");
        assert_eq!(duration(3700.), "1h 1m");
    }

    #[test]
    fn signing_in_is_suggested_when_that_is_the_trouble() {
        assert!(not_signed_in("warming up\nError: 401 Unauthorized\n"));
        assert_eq!(exit_message(Agent::Codex, "Error: 401 Unauthorized"), "Codex isn't signed in.");
        assert!(!not_signed_in(""));
        assert_eq!(exit_message(Agent::Claude, ""), "Claude stopped unexpectedly.");
        // What an agent that is still running says when a turn fails.
        assert!(says_signed_out("Not logged in \u{00b7} Please run /login"));
        assert!(says_signed_out("OAuth token has expired. Please obtain a new token"));
        // As Claude Code 2.1.340 put it once its sign-in could not be renewed.
        assert!(says_signed_out(
            "Failed to authenticate: OAuth session expired and could not be refreshed"
        ));
        assert!(says_signed_out("unexpected status 401 Unauthorized: token_expired"));
        assert!(!says_signed_out("Rate limit reached, try again in 20s"));
        assert!(!says_signed_out("The model is overloaded"));
    }

    #[test]
    fn only_pages_open_from_a_chat_on_another_machine() {
        assert!(is_web_address("https://example.com/docs"));
        assert!(is_web_address("HTTP://example.com"));
        assert!(is_web_address("mailto:someone@example.com"));
        for address in ["smb://files.example.com/share", "ssh://box", "vscode://open?x", "x-apple.systempreferences:", "file:///etc/hosts", "notes"] {
            assert!(!is_web_address(address), "{address}");
        }
    }

    #[test]
    fn only_slash_cd_is_taken_as_the_command() {
        assert_eq!(cd_command("/cd"), Some(""));
        assert_eq!(cd_command(" /cd  ~/code/app "), Some("~/code/app"));
        assert_eq!(cd_command("/cd my folder"), Some("my folder"));
        assert_eq!(cd_command("/cdr"), None);
        assert_eq!(cd_command("run /cd there"), None);
    }
}
