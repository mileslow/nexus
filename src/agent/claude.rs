//! Claude Code without its terminal interface: `claude -p` reading and
//! writing JSON lines, and the chat logs it keeps on disk.
//!
//! The agent prints one JSON object per line: `stream_event`s with the
//! reply as it is written, an `assistant` message for each finished block,
//! `user` messages with tool results, and a `result` when a turn is over.
//! It asks whether it may use a tool with a `control_request`, which is
//! answered on its input with a `control_response`.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::commands::Command;
use super::tools;
use super::transcript::{
    effort_name, Answer, Ask, Choice, FileDiff, FilesSince, Model, Question, Todo, TodoState, Tool,
    ToolKind, TurnEnd, Update,
};

/// The most of a chat log read to show its history.
pub const HISTORY_BYTES: u64 = 6 * 1024 * 1024;

/// What Claude Code is asked for on top of talking JSON.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Extras {
    /// Summaries of its thinking, which it leaves out of JSON otherwise.
    pub summaries: bool,
    /// The tools that work the person's own Chrome, signed in as it is,
    /// which it leaves out of `claude -p` otherwise, whatever its `/chrome`
    /// is set to.
    pub chrome: bool,
}

impl Extras {
    pub const ALL: Extras = Extras { summaries: true, chrome: true };

    /// Stops asking for what a Claude Code that would not start says it
    /// doesn't know. `false` when that is not why it stopped.
    pub fn drop_refused(&mut self, errors: &str) -> bool {
        let before = *self;
        self.summaries &= !errors.contains(THINKING_FLAG);
        self.chrome &= !errors.contains(CHROME_FLAG);
        *self != before
    }
}

/// The arguments that start Claude Code talking JSON, resuming `chat`.
pub fn arguments(chat: Option<&str>, extras: Extras) -> Vec<String> {
    let mut args: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        // Questions about using tools come to Nexus to answer.
        "--permission-prompt-tool",
        "stdio",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    if extras.summaries {
        args.push(THINKING_FLAG.into());
        args.push("summarized".into());
    }
    if extras.chrome {
        args.push(CHROME_FLAG.into());
    }
    if let Some(chat) = chat {
        args.push("--resume".into());
        args.push(chat.into());
    }
    args
}

/// Asks for thinking to be shown. Versions of Claude Code from before it
/// refuse to start when given it.
pub const THINKING_FLAG: &str = "--thinking-display";

/// Connects Claude in Chrome. Versions from before it refuse to start, too.
pub const CHROME_FLAG: &str = "--chrome";

/// A block of the reply being streamed.
struct Block {
    id: String,
    kind: BlockKind,
    /// Its finished form has arrived in an `assistant` message.
    finished: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Text,
    Thinking,
    Tool,
}

/// A tool request waiting on the person.
struct Pending {
    input: Value,
    suggestions: Option<Value>,
}

/// Reads what Claude Code prints and writes what it is sent.
pub struct Claude {
    cwd: PathBuf,
    /// The API message being streamed, and its blocks by index.
    message: String,
    blocks: HashMap<u64, Block>,
    /// How many blocks without a streamed start were seen, for their ids.
    unstreamed: usize,
    pending: HashMap<String, Pending>,
    next_request: u64,
    /// Tool calls seen so far, by id, to read their results by.
    tools: HashMap<String, (String, Value)>,
    /// The question about how full the context is still to be answered.
    usage_request: Option<String>,
    /// How many tokens the chat's context holds, as last heard.
    context: Option<u64>,
    /// The trial run of putting the files back to before a message: the
    /// request, and the message.
    files_preview: Option<(String, String)>,
    /// Going back to before a message, as far as it has got.
    rewind: Option<Rewind>,
    /// The handshake, whose answer lists the models on offer.
    initialize_request: Option<String>,
    /// The question about settings, whose answer names the model running.
    settings_request: Option<String>,
    /// Switching to another model: the request, and the model.
    model_request: Option<(String, String)>,
    /// Changing how hard the model thinks: the request, and the level.
    effort_request: Option<(String, Option<String>)>,
    /// Whether it is offered Nexus's own tools, which work only on the
    /// files of this machine.
    own_tools: bool,
    /// The commands it lists for `/`, as last heard.
    commands: Vec<Command>,
    /// A `/` command was sent: once its turn ends, the model and level of
    /// thinking are asked for again, which it may have changed.
    command_sent: bool,
}

/// Going back to before one of the person's messages: first, if asked,
/// putting the files back as they were then, then the conversation.
struct Rewind {
    /// The request waiting on an answer.
    request: String,
    message: String,
    /// The latest message Nexus has seen, so Claude Code can tell the
    /// conversation has not moved on since.
    last_seen: Option<String>,
    /// Whether the request waiting is the one for the files.
    files: bool,
}

impl Claude {
    pub fn new(cwd: PathBuf) -> Self {
        Claude {
            cwd,
            message: String::new(),
            blocks: HashMap::new(),
            unstreamed: 0,
            pending: HashMap::new(),
            next_request: 0,
            tools: HashMap::new(),
            usage_request: None,
            context: None,
            files_preview: None,
            rewind: None,
            initialize_request: None,
            settings_request: None,
            model_request: None,
            effort_request: None,
            own_tools: false,
            commands: Vec::new(),
            command_sent: false,
        }
    }

    /// Offers it Nexus's own tools, such as opening a file in the viewer.
    pub fn offer_tools(&mut self) {
        self.own_tools = true;
    }

    /// The folder it turned out to run in: paths are shown from there.
    pub fn set_cwd(&mut self, cwd: PathBuf) {
        self.cwd = cwd;
    }

    /// The commands a turn's start names, when they are not the ones
    /// already known, as when a skill was added: those known keep what
    /// was said of them, and the new ones are listed by name alone. It
    /// names some by another of their names than the list does.
    fn commands_named(&mut self, init: &Value) -> Option<Vec<Command>> {
        let names: Vec<&str> = init
            .get("slash_commands")?
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| listed(name))
            .collect();
        let known: Vec<Option<&Command>> = names
            .iter()
            .map(|&name| self.commands.iter().find(|command| command.answers_to(name)))
            .collect();
        let same = known.iter().all(Option::is_some) && names.len() == self.commands.len();
        if names.is_empty() || same {
            return None;
        }
        let commands: Vec<Command> = names
            .iter()
            .zip(known)
            .map(|(&name, known)| known.cloned().unwrap_or_else(|| Command::new(name, "", "")))
            .collect();
        self.commands = commands.clone();
        Some(commands)
    }

    fn request_id(&mut self) -> String {
        self.next_request += 1;
        format!("nexus-{}", self.next_request)
    }

    /// The first thing to send: the handshake that lets Nexus answer
    /// questions about tools, then the `model` to run on and the `effort`
    /// to think with, where they were picked.
    pub fn start(&mut self, model: Option<&str>, effort: Option<&str>) -> Vec<String> {
        let id = self.request_id();
        self.initialize_request = Some(id.clone());
        let mut initialize = json!({"subtype": "initialize"});
        if self.own_tools {
            // Claude Code asks Nexus, on its output, what the server holds.
            initialize["sdkMcpServers"] = json!([tools::SERVER]);
        }
        let mut lines = vec![
            json!({
                "type": "control_request",
                "request_id": id,
                "request": initialize,
            })
            .to_string(),
            self.ask_context_usage(),
        ];
        if let Some(model) = model {
            lines.extend(self.set_model(model));
        }
        if let Some(effort) = effort {
            lines.extend(self.set_effort(Some(effort)));
        }
        // Either answer asks which model runs, and how hard it thinks.
        if model.is_none() && effort.is_none() {
            lines.push(self.ask_settings());
        }
        lines
    }

    /// Has the model think at `effort` from the next reply on, or at its
    /// own default for none.
    pub fn set_effort(&mut self, effort: Option<&str>) -> Vec<String> {
        let id = self.request_id();
        self.effort_request = Some((id.clone(), effort.map(str::to_owned)));
        vec![json!({
            "type": "control_request",
            "request_id": id,
            "request": {"subtype": "apply_flag_settings", "settings": {"effortLevel": effort}},
        })
        .to_string()]
    }

    /// Switches the chat to `model`, from the next reply on.
    pub fn set_model(&mut self, model: &str) -> Vec<String> {
        let id = self.request_id();
        self.model_request = Some((id.clone(), model.to_string()));
        vec![json!({
            "type": "control_request",
            "request_id": id,
            "request": {"subtype": "set_model", "model": model},
        })
        .to_string()]
    }

    /// Asks for the settings in force, which name the model running.
    fn ask_settings(&mut self) -> String {
        let id = self.request_id();
        self.settings_request = Some(id.clone());
        json!({
            "type": "control_request",
            "request_id": id,
            "request": {"subtype": "get_settings"},
        })
        .to_string()
    }

    /// Asks how full the context is and how much it holds. The summary is
    /// worked out from the last reply without asking the model anything.
    fn ask_context_usage(&mut self) -> String {
        let id = self.request_id();
        self.usage_request = Some(id.clone());
        json!({
            "type": "control_request",
            "request_id": id,
            "request": {"subtype": "get_context_usage", "detail": "summary"},
        })
        .to_string()
    }

    /// How full the context is, from what a reply says it was sent and
    /// wrote. Nothing for a reply that says nothing of it.
    fn context_from(&mut self, usage: Option<&Value>, updates: &mut Vec<Update>) {
        let Some(tokens) = usage.map(context_tokens).filter(|tokens| *tokens > 0) else {
            return;
        };
        self.context = Some(tokens);
        updates.push(Update::Usage {
            tokens,
            window: None,
        });
    }

    /// Sends a message under `id`, which going back to before it later
    /// names it by.
    pub fn send(&mut self, text: &str, id: &str) -> Vec<String> {
        self.command_sent |= text.trim_start().starts_with('/');
        vec![json!({
            "type": "user",
            "uuid": id,
            "message": {"role": "user", "content": [{"type": "text", "text": text}]},
            "parent_tool_use_id": null,
            "session_id": "",
        })
        .to_string()]
    }

    /// Asks what putting the files back to before `message` would undo,
    /// without doing it.
    pub fn preview_files(&mut self, message: &str) -> Vec<String> {
        let id = self.request_id();
        self.files_preview = Some((id.clone(), message.to_string()));
        vec![json!({
            "type": "control_request",
            "request_id": id,
            "request": {"subtype": "rewind_files", "user_message_id": message, "dry_run": true},
        })
        .to_string()]
    }

    /// Goes back to before `message`, dropping it and everything after,
    /// and first puts the files back as they were then if `files`.
    pub fn rewind(&mut self, message: &str, last_seen: Option<&str>, files: bool) -> Vec<String> {
        let request = self.request_id();
        self.rewind = Some(Rewind {
            request: request.clone(),
            message: message.to_string(),
            last_seen: last_seen.map(str::to_owned),
            files,
        });
        vec![if files {
            rewind_files_request(&request, message)
        } else {
            rewind_conversation_request(&request, message, last_seen)
        }]
    }

    pub fn interrupt(&mut self) -> Vec<String> {
        let id = self.request_id();
        vec![json!({
            "type": "control_request",
            "request_id": id,
            "request": {"subtype": "interrupt"},
        })
        .to_string()]
    }

    /// Answers a question about using a tool. `answers` holds the options
    /// picked for each question the tool asks, if it asks any.
    pub fn answer(
        &mut self,
        request: &str,
        answer: Answer,
        answers: &[(String, String)],
    ) -> Vec<String> {
        let Some(pending) = self.pending.remove(request) else {
            return Vec::new();
        };
        let response = match answer {
            Answer::Deny => json!({
                "behavior": "deny",
                "message": "The user declined this.",
            }),
            Answer::Allow | Answer::AlwaysAllow => {
                let mut input = pending.input;
                if !answers.is_empty() {
                    if let Value::Object(fields) = &mut input {
                        let picked: serde_json::Map<String, Value> = answers
                            .iter()
                            .map(|(question, option)| (question.clone(), Value::from(option.clone())))
                            .collect();
                        fields.insert("answers".into(), Value::Object(picked));
                    }
                }
                let mut response = json!({"behavior": "allow", "updatedInput": input});
                if answer == Answer::AlwaysAllow {
                    if let Some(suggestions) = pending.suggestions {
                        response["updatedPermissions"] = suggestions;
                    }
                }
                response
            }
        };
        vec![json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": request, "response": response},
        })
        .to_string()]
    }

    /// Reads one line Claude Code printed. Returns what it means, and any
    /// lines to send back at once.
    pub fn read_line(&mut self, line: &str) -> (Vec<Update>, Vec<String>) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return (Vec::new(), Vec::new());
        };
        let mut updates = Vec::new();
        let mut replies = Vec::new();
        // A sub-agent's work belongs to the tool call that started it.
        let parent = value
            .get("parent_tool_use_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        match str_at(&value, "type") {
            "system" => match str_at(&value, "subtype") {
                // Every turn begins with it, those Claude Code starts by
                // itself too, as when a task in the background finishes.
                "init" => {
                    if let Some(id) = value.get("session_id").and_then(Value::as_str) {
                        updates.push(Update::Session {
                            id: id.to_string(),
                            model: value
                                .get("model")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                        });
                    }
                    updates.push(Update::TurnStarted);
                    if let Some(commands) = self.commands_named(&value) {
                        updates.push(Update::Commands(commands));
                    }
                }
                "compact_boundary" => updates.push(Update::Notice {
                    error: false,
                    text: "The conversation was compacted".into(),
                }),
                _ => {}
            },
            "stream_event" if parent.is_none() => {
                if let Some(event) = value.get("event") {
                    self.stream_event(event, &mut updates);
                }
            }
            "assistant" => match parent {
                Some(parent) => {
                    for block in blocks_of(&value) {
                        if str_at(block, "type") == "tool_use" {
                            updates.push(Update::SubagentStep {
                                parent: parent.clone(),
                            });
                        }
                    }
                }
                None => self.assistant(&value, true, &mut updates),
            },
            "user" if parent.is_none() => {
                self.tool_results(&value, "tool_use_result", &mut updates);
            }
            "result" => {
                updates.push(Update::TurnEnded(turn_end(&value)));
                // The size of the window, in case the question below goes
                // unanswered, as it does in an older Claude Code.
                if let (Some(tokens), Some(window)) = (self.context, largest_window(&value)) {
                    updates.push(Update::Usage {
                        tokens,
                        window: Some(window),
                    });
                }
                replies.push(self.ask_context_usage());
                if std::mem::take(&mut self.command_sent) {
                    replies.push(self.ask_settings());
                }
            }
            "control_response" => {
                let response = value.get("response").unwrap_or(&Value::Null);
                let request_id = str_at(response, "request_id");
                if self.files_preview.as_ref().is_some_and(|(request, _)| request == request_id) {
                    let (_, message) = self.files_preview.take().expect("checked above");
                    updates.push(Update::FilesSince {
                        message,
                        files: files_since(response),
                    });
                }
                if self.rewind.as_ref().is_some_and(|rewind| rewind.request == request_id) {
                    let rewind = self.rewind.take().expect("checked above");
                    let answer = response.get("response").unwrap_or(&Value::Null);
                    let failure = (str_at(response, "subtype") == "error"
                        || answer.get("canRewind") == Some(&Value::Bool(false))
                        || (!rewind.files && answer.get("rewound") != Some(&Value::Bool(true))))
                    .then(|| refusal(response));
                    match (failure, rewind.files) {
                        // Working, or about to: it goes back once stopped.
                        (Some(_), _) if busy(response) => updates.push(Update::RewindBusy),
                        (Some(why), true) => {
                            updates.push(Update::Rewound(Err(format!("The files couldn't be put back: {why}"))))
                        }
                        (Some(why), false) => updates.push(Update::Rewound(Err(why))),
                        // The files are back; now the conversation.
                        (None, true) => {
                            let request = self.request_id();
                            replies.push(rewind_conversation_request(
                                &request,
                                &rewind.message,
                                rewind.last_seen.as_deref(),
                            ));
                            self.rewind = Some(Rewind {
                                request,
                                files: false,
                                ..rewind
                            });
                        }
                        (None, false) => updates.push(Update::Rewound(Ok(()))),
                    }
                }
                if self.initialize_request.as_deref() == Some(request_id) {
                    self.initialize_request = None;
                    let answer = response.get("response").unwrap_or(&Value::Null);
                    let models = models_offered(answer);
                    if !models.is_empty() {
                        updates.push(Update::Models(models));
                    }
                    let commands = commands_offered(answer);
                    if !commands.is_empty() {
                        self.commands = commands.clone();
                        updates.push(Update::Commands(commands));
                    }
                }
                if self.settings_request.as_deref() == Some(request_id) {
                    self.settings_request = None;
                    if let Some(model) = response.pointer("/response/applied/model").and_then(Value::as_str) {
                        updates.push(Update::Model(model.to_string()));
                    }
                    if let Some(effort) = response.pointer("/response/applied/effort").and_then(Value::as_str) {
                        updates.push(Update::Effort(effort.to_string()));
                    }
                }
                if self.effort_request.as_ref().is_some_and(|(request, _)| request == request_id) {
                    let (_, effort) = self.effort_request.take().expect("checked above");
                    if str_at(response, "subtype") == "error" {
                        let level = effort.as_deref().map_or("the default".into(), effort_name);
                        updates.push(Update::Notice {
                            error: true,
                            text: format!("Couldn't set thinking to {level}: {}", refusal(response)),
                        });
                    }
                    // How hard it thinks now, whether or not that changed.
                    replies.push(self.ask_settings());
                }
                if self.model_request.as_ref().is_some_and(|(request, _)| request == request_id) {
                    let (_, model) = self.model_request.take().expect("checked above");
                    if str_at(response, "subtype") == "error" {
                        updates.push(Update::Notice {
                            error: true,
                            text: format!("Couldn't switch to {model}: {}", refusal(response)),
                        });
                    }
                    // Which model runs now, whether or not it switched.
                    replies.push(self.ask_settings());
                }
                if self.usage_request.as_deref() == Some(request_id) {
                    self.usage_request = None;
                    let answer = response.get("response").unwrap_or(&Value::Null);
                    let tokens = answer.get("totalTokens").and_then(Value::as_u64);
                    let window = answer.get("maxTokens").and_then(Value::as_u64);
                    if let (Some(tokens), Some(window)) = (tokens, window.filter(|window| *window > 0)) {
                        self.context = Some(tokens);
                        updates.push(Update::Usage {
                            tokens,
                            window: Some(window),
                        });
                    }
                }
            }
            "control_request" => {
                let request_id = str_at(&value, "request_id").to_string();
                let request = value.get("request").cloned().unwrap_or(Value::Null);
                let subtype = str_at(&request, "subtype");
                if subtype == "can_use_tool"
                    && self.own_tools
                    && str_at(&request, "tool_name") == tools::CLAUDE_OPEN_FILE
                {
                    // Showing a file needs no one's leave.
                    let input = request.get("input").cloned().unwrap_or(Value::Null);
                    replies.push(success(&request_id, json!({"behavior": "allow", "updatedInput": input})));
                } else if subtype == "can_use_tool" {
                    updates.push(Update::Ask(self.ask(&request_id, &request)));
                } else if subtype == "mcp_message" && self.own_tools && str_at(&request, "server_name") == tools::SERVER {
                    let message = request.get("message").unwrap_or(&Value::Null);
                    let answer = self.mcp_message(message, &mut updates);
                    replies.push(success(&request_id, json!({"mcp_response": answer})));
                } else {
                    replies.push(
                        json!({
                            "type": "control_response",
                            "response": {
                                "subtype": "error",
                                "request_id": request_id,
                                "error": "Nexus does not handle this request",
                            },
                        })
                        .to_string(),
                    );
                }
            }
            "control_cancel_request" => {
                let request_id = str_at(&value, "request_id").to_string();
                if self.pending.remove(&request_id).is_some() {
                    updates.push(Update::Answered {
                        request: request_id,
                        label: "Withdrawn".into(),
                    });
                }
            }
            _ => {}
        }
        (updates, replies)
    }

    fn stream_event(&mut self, event: &Value, updates: &mut Vec<Update>) {
        let index = event.get("index").and_then(Value::as_u64).unwrap_or(0);
        match str_at(event, "type") {
            "message_start" => {
                self.message = event
                    .pointer("/message/id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                self.blocks.clear();
                self.context_from(event.pointer("/message/usage"), updates);
            }
            "message_delta" => {
                // The final count, where it has what was sent as well as
                // what was written: some versions give only the latter.
                let usage = event.get("usage").filter(|usage| usage.get("input_tokens").is_some());
                self.context_from(usage, updates);
            }
            "content_block_start" => {
                let block = event.get("content_block").unwrap_or(&Value::Null);
                let (kind, id) = match str_at(block, "type") {
                    "text" => (BlockKind::Text, format!("{}:{index}", self.message)),
                    "thinking" | "redacted_thinking" => {
                        let id = format!("{}:{index}", self.message);
                        updates.push(Update::ThinkingDelta {
                            id: id.clone(),
                            text: String::new(),
                        });
                        (BlockKind::Thinking, id)
                    }
                    "tool_use" | "server_tool_use" => {
                        let id = str_at(block, "id").to_string();
                        let name = str_at(block, "name");
                        // Shown at once, so a long edit is seen being written.
                        if name != "AskUserQuestion" {
                            updates.push(Update::Tool(
                                tool_for(&id, name, &Value::Null, &self.cwd),
                            ));
                        }
                        (BlockKind::Tool, id)
                    }
                    _ => return,
                };
                self.blocks.insert(
                    index,
                    Block {
                        id,
                        kind,
                        finished: false,
                    },
                );
            }
            "content_block_delta" => {
                let Some(block) = self.blocks.get(&index) else {
                    return;
                };
                let delta = event.get("delta").unwrap_or(&Value::Null);
                match str_at(delta, "type") {
                    "text_delta" => updates.push(Update::TextDelta {
                        id: block.id.clone(),
                        text: str_at(delta, "text").to_string(),
                    }),
                    "thinking_delta" => updates.push(Update::ThinkingDelta {
                        id: block.id.clone(),
                        text: str_at(delta, "thinking").to_string(),
                    }),
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let Some(block) = self.blocks.get(&index) {
                    if block.kind != BlockKind::Tool {
                        updates.push(Update::Finish(block.id.clone()));
                    }
                }
            }
            _ => {}
        }
    }

    /// The id of the streamed block a finished one of this kind completes.
    fn streamed_block(&mut self, kind: BlockKind) -> Option<String> {
        let mut open: Vec<(&u64, &mut Block)> = self
            .blocks
            .iter_mut()
            .filter(|(_, block)| block.kind == kind && !block.finished)
            .collect();
        open.sort_by_key(|(index, _)| **index);
        let (_, block) = open.into_iter().next()?;
        block.finished = true;
        Some(block.id.clone())
    }

    /// An id for a block that was not streamed, unique within the chat.
    fn fresh_id(&mut self, message: &str) -> String {
        self.unstreamed += 1;
        format!("{message}:u{}", self.unstreamed)
    }

    /// Reads an `assistant` message: finished text, thinking and tool calls.
    fn assistant(&mut self, value: &Value, live: bool, updates: &mut Vec<Update>) {
        let message = value
            .pointer("/message/id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let live = live && message == self.message;
        self.context_from(value.pointer("/message/usage"), updates);
        for block in blocks_of(value) {
            match str_at(block, "type") {
                "text" => {
                    let streamed = if live {
                        self.streamed_block(BlockKind::Text)
                    } else {
                        None
                    };
                    let id = streamed.unwrap_or_else(|| self.fresh_id(message));
                    updates.push(Update::Text {
                        id,
                        text: str_at(block, "text").to_string(),
                    });
                }
                "thinking" | "redacted_thinking" => {
                    let streamed = if live {
                        self.streamed_block(BlockKind::Thinking)
                    } else {
                        None
                    };
                    let id = streamed.unwrap_or_else(|| self.fresh_id(message));
                    updates.push(Update::Thinking {
                        id,
                        text: str_at(block, "thinking").to_string(),
                    });
                }
                "tool_use" | "server_tool_use" => {
                    if live {
                        self.streamed_block(BlockKind::Tool);
                    }
                    let id = str_at(block, "id");
                    let name = str_at(block, "name");
                    let input = block.get("input").cloned().unwrap_or(Value::Null);
                    self.tools
                        .insert(id.to_string(), (name.to_string(), input.clone()));
                    updates.push(Update::Tool(tool_for(id, name, &input, &self.cwd)));
                }
                _ => {}
            }
        }
    }

    /// Reads the tool results in a `user` message. `extra` names the field
    /// holding what the tool reported besides its text.
    fn tool_results(&mut self, value: &Value, extra: &str, updates: &mut Vec<Update>) {
        let report = value.get(extra);
        for block in blocks_of(value) {
            if str_at(block, "type") != "tool_result" {
                continue;
            }
            let id = str_at(block, "tool_use_id");
            let ok = !block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let text = result_text(block.get("content"));
            let (name, input) = self
                .tools
                .get(id)
                .cloned()
                .unwrap_or_else(|| (String::new(), Value::Null));
            if let Some(text) = original(&name, ok, report) {
                updates.push(Update::Original {
                    id: id.to_string(),
                    text,
                });
            }
            updates.push(tool_result(id, &name, &input, ok, text, report));
        }
    }

    /// Answers a JSON-RPC message for Nexus's own MCP server.
    fn mcp_message(&mut self, message: &Value, updates: &mut Vec<Update>) -> Value {
        let params = message.get("params").unwrap_or(&Value::Null);
        let result = match str_at(message, "method") {
            "initialize" => {
                let version = params
                    .get("protocolVersion")
                    .cloned()
                    .unwrap_or_else(|| json!("2025-06-18"));
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": tools::SERVER, "title": "Nexus", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": tools::INSTRUCTIONS,
                })
            }
            "tools/list" => json!({"tools": tools::mcp_tools()}),
            "tools/call" if str_at(params, "name") == tools::OPEN_FILE => {
                let arguments = params.get("arguments").unwrap_or(&Value::Null);
                match tools::opening(arguments, &self.cwd) {
                    Ok(opening) => {
                        let text = tools::opened(&opening, &self.cwd);
                        updates.push(Update::OpenFile(opening));
                        json!({"content": [{"type": "text", "text": text}]})
                    }
                    Err(why) => json!({"content": [{"type": "text", "text": why}], "isError": true}),
                }
            }
            "tools/call" => json!({
                "content": [{"type": "text", "text": format!("Nexus has no tool named {}.", str_at(params, "name"))}],
                "isError": true,
            }),
            // A notification, which wants no answer of its own.
            _ if message.get("id").is_none() => json!({}),
            _ => {
                return json!({
                    "jsonrpc": "2.0",
                    "id": message.get("id"),
                    "error": {"code": -32601, "message": "Method not found"},
                })
            }
        };
        let mut answer = json!({"jsonrpc": "2.0", "result": result});
        if let Some(id) = message.get("id") {
            answer["id"] = id.clone();
        }
        answer
    }

    fn ask(&mut self, request_id: &str, request: &Value) -> Ask {
        let tool = str_at(request, "tool_name").to_string();
        let input = request.get("input").cloned().unwrap_or(Value::Null);
        let suggestions = request
            .get("permission_suggestions")
            .filter(|value| value.as_array().is_some_and(|list| !list.is_empty()))
            .cloned();
        let shown = tool_for("", &tool, &input, &self.cwd);
        let mut detail = shown.subject.clone();
        if let Some(reason) = request
            .get("description")
            .or_else(|| request.get("decision_reason"))
            .and_then(Value::as_str)
        {
            if detail.is_empty() {
                detail = reason.to_string();
            }
        }
        let questions = questions(&input);
        let title = request
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| match tool.as_str() {
                "AskUserQuestion" => "Claude has a question".into(),
                "ExitPlanMode" => "Start on the plan?".into(),
                _ => format!("Allow {}?", shown_name(&tool)),
            });
        let mut choices = vec![Choice {
            label: if tool == "ExitPlanMode" {
                "Approve".into()
            } else {
                "Allow".into()
            },
            answer: Answer::Allow,
        }];
        if suggestions.is_some() {
            choices.push(Choice {
                label: "Always allow".into(),
                answer: Answer::AlwaysAllow,
            });
        }
        choices.push(Choice {
            label: if tool == "ExitPlanMode" {
                "Keep planning".into()
            } else {
                "Deny".into()
            },
            answer: Answer::Deny,
        });
        if !questions.is_empty() {
            choices.retain(|choice| choice.answer == Answer::Deny);
        }
        self.pending.insert(
            request_id.to_string(),
            Pending { input, suggestions },
        );
        Ask {
            request: request_id.to_string(),
            title,
            detail,
            choices,
            questions,
            answered: None,
        }
    }
}

/// The answer that a request Claude Code made went well, saying `response`.
fn success(request: &str, response: Value) -> String {
    json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": request, "response": response},
    })
    .to_string()
}

/// The questions an `AskUserQuestion` call asks.
fn questions(input: &Value) -> Vec<Question> {
    let Some(list) = input.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .map(|question| Question {
            text: str_at(question, "question").to_string(),
            header: str_at(question, "header").to_string(),
            options: question
                .get("options")
                .and_then(Value::as_array)
                .map(|options| {
                    options
                        .iter()
                        .map(|option| match option {
                            Value::String(label) => label.clone(),
                            _ => str_at(option, "label").to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            multiple: question
                .get("multiSelect")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
        .collect()
}

fn str_at<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn blocks_of(value: &Value) -> impl Iterator<Item = &Value> {
    value
        .pointer("/message/content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// The text of a tool result, which is a string or a list of blocks.
fn result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A tool's name as people read it: `mcp__github__get_issue` becomes
/// `github: get_issue`.
fn shown_name(name: &str) -> String {
    match name.strip_prefix("mcp__") {
        Some(rest) => match rest.split_once("__") {
            Some((server, tool)) => format!("{server}: {tool}"),
            None => rest.to_string(),
        },
        None => name.to_string(),
    }
}

/// What a tool call is, from its name and input.
fn tool_for(id: &str, name: &str, input: &Value, cwd: &Path) -> Tool {
    let text = |key: &str| str_at(input, key).to_string();
    let file = text("file_path");
    let file = if file.is_empty() {
        text("notebook_path")
    } else {
        file
    };
    match name {
        "Read" => {
            let mut tool = Tool::new(id, ToolKind::Read, name).on_file(&file, cwd);
            let offset = input.get("offset").and_then(Value::as_u64);
            let limit = input.get("limit").and_then(Value::as_u64);
            if let (Some(offset), Some(limit)) = (offset, limit) {
                tool.detail = format!("lines {}–{}", offset, offset + limit.saturating_sub(1));
            }
            tool
        }
        "Edit" | "MultiEdit" | "NotebookEdit" => {
            let mut tool = Tool::new(id, ToolKind::Edit, name).on_file(&file, cwd);
            if name == "Edit" && input.get("old_string").is_some() {
                tool.diff = Some(FileDiff::between(
                    str_at(input, "old_string"),
                    str_at(input, "new_string"),
                ));
            }
            tool
        }
        "Write" => {
            let mut tool = Tool::new(id, ToolKind::Create, name).on_file(&file, cwd);
            if let Some(content) = input.get("content").and_then(Value::as_str) {
                tool.diff = Some(FileDiff::created(content));
            }
            tool
        }
        "Bash" | "PowerShell" => Tool::new(id, ToolKind::Command, name)
            .with_subject(text("command"))
            .with_detail(text("description")),
        "Grep" => {
            let place = [text("glob"), text("path")]
                .into_iter()
                .find(|place| !place.is_empty())
                .unwrap_or_default();
            Tool::new(id, ToolKind::Search, name)
                .with_subject(text("pattern"))
                .with_detail(place)
        }
        "Glob" => Tool::new(id, ToolKind::List, name).with_subject(text("pattern")),
        "LS" => Tool::new(id, ToolKind::List, name).on_file(&text("path"), cwd),
        "WebFetch" => Tool::new(id, ToolKind::Fetch, name).with_subject(text("url")),
        "WebSearch" => Tool::new(id, ToolKind::WebSearch, name).with_subject(text("query")),
        "Task" | "Agent" => Tool::new(id, ToolKind::Task, name)
            .with_subject(text("description"))
            .with_detail(text("subagent_type")),
        "TodoWrite" => {
            let mut tool = Tool::new(id, ToolKind::Todo, name);
            tool.todos = input
                .get("todos")
                .and_then(Value::as_array)
                .map(|todos| {
                    todos
                        .iter()
                        .map(|todo| Todo {
                            text: str_at(todo, "content").to_string(),
                            state: TodoState::parse(str_at(todo, "status")),
                        })
                        .collect()
                })
                .unwrap_or_default();
            tool
        }
        "ExitPlanMode" => {
            let mut tool = Tool::new(id, ToolKind::Plan, name);
            tool.output = text("plan");
            tool
        }
        "AskUserQuestion" => {
            let asked: Vec<String> = questions(input)
                .into_iter()
                .map(|question| question.text)
                .collect();
            Tool::new(id, ToolKind::Question, name).with_subject(asked.join(" · "))
        }
        tools::CLAUDE_OPEN_FILE => tools::open_row(id, name, input, cwd),
        _ if name.starts_with("mcp__") => {
            Tool::new(id, ToolKind::Mcp, name).with_subject(shown_name(name))
        }
        _ => {
            const KEYS: [&str; 8] = [
                "file_path", "path", "command", "pattern", "query", "url", "skill", "description",
            ];
            let subject = KEYS
                .iter()
                .map(|key| text(key))
                .find(|value| !value.is_empty())
                .unwrap_or_default();
            Tool::new(id, ToolKind::Other, name).with_subject(subject)
        }
    }
}

/// What the file a successful edit changed held before it: Claude Code
/// reports it with the edit, and a file it created held nothing.
fn original(name: &str, ok: bool, report: Option<&Value>) -> Option<String> {
    let report = report.filter(|_| ok && matches!(name, "Edit" | "MultiEdit" | "Write"))?;
    if str_at(report, "type") == "create" {
        return Some(String::new());
    }
    ["originalFile", "originalFileContents"]
        .iter()
        .find_map(|key| report.get(*key).and_then(Value::as_str))
        .map(str::to_owned)
}

/// What a tool's result adds to its row.
fn tool_result(
    id: &str,
    name: &str,
    input: &Value,
    ok: bool,
    text: String,
    report: Option<&Value>,
) -> Update {
    let report = report.filter(|report| report.is_object());
    let mut diff = None;
    let mut detail = None;
    let mut output = Some(text);
    match name {
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => {
            output = (!ok).then(|| output.take().unwrap_or_default());
            if let Some(report) = report {
                let hunks = report.get("structuredPatch").and_then(Value::as_array);
                if str_at(report, "type") == "create" {
                    diff = Some(FileDiff::created(str_at(report, "content")));
                } else if let Some(hunks) = hunks.filter(|hunks| !hunks.is_empty()) {
                    diff = Some(FileDiff::hunks(hunks.iter().map(|hunk| {
                        let number = |key: &str| hunk.get(key).and_then(Value::as_u64).unwrap_or(1) as u32;
                        let lines = hunk
                            .get("lines")
                            .and_then(Value::as_array)
                            .map(|lines| lines.iter().filter_map(Value::as_str).collect())
                            .unwrap_or_default();
                        (number("oldStart"), number("newStart"), lines)
                    })));
                }
            }
        }
        "Read" => {
            let lines = report
                .and_then(|report| report.pointer("/file/numLines"))
                .and_then(Value::as_u64);
            if let (Some(lines), true) = (lines, input.get("offset").is_none()) {
                detail = Some(format!("{lines} lines"));
            }
            // The file itself is not worth keeping a second copy of.
            output = (!ok).then(|| output.take().unwrap_or_default());
        }
        "TodoWrite" => output = None,
        // The file is open in the viewer; only why it is not is worth saying.
        tools::CLAUDE_OPEN_FILE => output = (!ok).then(|| output.take().unwrap_or_default()),
        _ => {}
    }
    Update::ToolDone {
        id: id.to_string(),
        ok,
        output,
        diff,
        detail,
    }
}

fn turn_end(value: &Value) -> TurnEnd {
    let subtype = str_at(value, "subtype");
    let reason = str_at(value, "terminal_reason");
    let stopped = reason.contains("interrupt") || reason.contains("abort");
    let is_error = value
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let error = (is_error && !stopped).then(|| {
        let text = str_at(value, "result");
        if text.is_empty() {
            subtype.replace('_', " ")
        } else {
            text.to_string()
        }
    });
    TurnEnd {
        seconds: value
            .get("duration_ms")
            .and_then(Value::as_f64)
            .map(|ms| ms / 1000.),
        cost: value.get("total_cost_usd").and_then(Value::as_f64),
        stopped,
        error,
    }
}

/// The tokens a reply leaves in the context: all it was sent, cached or
/// not, and what it wrote.
fn context_tokens(usage: &Value) -> u64 {
    [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
        "output_tokens",
    ]
    .iter()
    .filter_map(|field| usage.get(*field).and_then(Value::as_u64))
    .sum()
}

/// The request the handshake of [`models_request`] goes under.
const MODELS_REQUEST: &str = "nexus-models";

/// What to send Claude Code to hear only which models it offers: the
/// handshake, whose answer lists them. No chat is started.
pub fn models_request() -> String {
    json!({
        "type": "control_request",
        "request_id": MODELS_REQUEST,
        "request": {"subtype": "initialize"},
    })
    .to_string()
}

/// The models in the answer to [`models_request`], if `line` is that
/// answer.
pub fn models_answer(line: &str) -> Option<Vec<Model>> {
    let value: Value = serde_json::from_str(line).ok()?;
    let response = value.get("response")?;
    let answer = str_at(&value, "type") == "control_response"
        && str_at(response, "request_id") == MODELS_REQUEST;
    answer.then(|| models_offered(response.get("response").unwrap_or(&Value::Null)))
}

/// The models the handshake's answer offers, as Claude Code's own `/model`
/// lists them. Its "Default" entry is another name for one of the others,
/// so it is left out: the list marks the model that actually runs.
fn models_offered(answer: &Value) -> Vec<Model> {
    answer
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|model| {
            let id = model.get("value").and_then(Value::as_str)?;
            if id == "default" {
                return None;
            }
            let name = model
                .get("displayName")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or(id);
            Some(Model {
                id: id.to_string(),
                resolved: model
                    .get("resolvedModel")
                    .and_then(Value::as_str)
                    .unwrap_or(id)
                    .to_string(),
                name: name.to_string(),
                description: str_at(model, "description").to_string(),
                more: model.get("overflow").and_then(Value::as_bool).unwrap_or(false),
                efforts: if model.get("supportsEffort").and_then(Value::as_bool).unwrap_or(false) {
                    model
                        .get("supportedEffortLevels")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                } else {
                    Vec::new()
                },
                default_effort: None,
            })
        })
        .collect()
}

/// The commands the handshake's answer lists, as Claude Code's own `/`
/// lists them, with the shorter wording it gives the list where it has
/// one.
fn commands_offered(answer: &Value) -> Vec<Command> {
    answer
        .get("commands")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|command| {
            let name = command.get("name").and_then(Value::as_str).filter(|name| listed(name))?;
            let description = Some(str_at(command, "menuDescription"))
                .filter(|text| !text.is_empty())
                .unwrap_or(str_at(command, "description"));
            Some(Command {
                name: name.to_string(),
                aliases: command
                    .get("aliases")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                hint: str_at(command, "argumentHint").to_string(),
                description: description.to_string(),
            })
        })
        .collect()
}

/// Whether a command is one for people to type: those whose names start
/// `_` are Claude Code's own plumbing.
fn listed(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('_')
}

/// The largest context window among the models a turn used: the chat's own
/// model has it, while smaller helpers may have had less.
fn largest_window(result: &Value) -> Option<u64> {
    result
        .get("modelUsage")?
        .as_object()?
        .values()
        .filter_map(|model| model.get("contextWindow").and_then(Value::as_u64))
        .max()
}

/// Where Claude Code keeps the log of chat `id`, if it can be found.
pub fn log_path(id: &str) -> Option<PathBuf> {
    let projects = crate::links::home_dir()?.join(".claude").join("projects");
    let name = format!("{id}.jsonl");
    std::fs::read_dir(projects)
        .ok()?
        .flatten()
        .map(|folder| folder.path().join(&name))
        .find(|path| path.is_file())
}

/// The conversation in a chat log, as updates, and the chat's title.
/// Only the end of a long log is read.
pub fn history(path: &Path, cwd: &Path) -> (Vec<Update>, Option<String>) {
    let Ok(mut file) = File::open(path) else {
        return (Vec::new(), None);
    };
    let size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    let start = size.saturating_sub(HISTORY_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return (Vec::new(), None);
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return (Vec::new(), None);
    }
    history_of(&String::from_utf8_lossy(&bytes), start > 0, cwd)
}

/// The conversation in `text`, the end of a chat log, as updates, and the
/// chat's title. `cut` says the log's start was left off, as it is when
/// only the end of a long one was read.
pub fn history_of(text: &str, cut: bool, cwd: &Path) -> (Vec<Update>, Option<String>) {
    let mut updates = Vec::new();
    let text = if cut {
        updates.push(Update::Notice {
            error: false,
            text: "Earlier messages are not shown".into(),
        });
        // The first line was cut in two.
        text.split_once('\n').map(|(_, rest)| rest).unwrap_or_default()
    } else {
        text
    };
    let title = read_history(text, cwd, &mut updates);
    (updates, title)
}

fn read_history(text: &str, cwd: &Path, updates: &mut Vec<Update>) -> Option<String> {
    let mut claude = Claude::new(cwd.to_path_buf());
    let mut title = None;
    let rows: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect();
    let kept = kept_after_rewinds(&rows);
    for (value, kept) in rows.iter().zip(kept) {
        let sidechain = value
            .get("isSidechain")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let meta = value.get("isMeta").and_then(Value::as_bool).unwrap_or(false);
        let kind = str_at(value, "type");
        // A title stays, whatever it was written beside.
        if sidechain || (!kept && kind != "ai-title" && kind != "summary") {
            continue;
        }
        match kind {
            "user" if !meta => {
                if let Some(said) = said_by_person(&value) {
                    let typed = matches!(said, Update::User(_));
                    updates.push(said);
                    let id = value.get("uuid").and_then(Value::as_str);
                    if let (true, Some(id)) = (typed, id) {
                        updates.push(Update::UserId(id.to_string()));
                    }
                }
                claude.tool_results(&value, "toolUseResult", updates);
            }
            "assistant" => claude.assistant(&value, false, updates),
            "system" => match str_at(&value, "subtype") {
                "turn_duration" => updates.push(Update::TurnEnded(TurnEnd {
                    seconds: value
                        .get("durationMs")
                        .and_then(Value::as_f64)
                        .map(|ms| ms / 1000.),
                    ..TurnEnd::default()
                })),
                "compact_boundary" => updates.push(Update::Notice {
                    error: false,
                    text: "The conversation was compacted".into(),
                }),
                _ => {}
            },
            "ai-title" => title = value.get("aiTitle").and_then(Value::as_str).map(str::to_owned),
            "summary" => {
                title = title.or_else(|| value.get("summary").and_then(Value::as_str).map(str::to_owned))
            }
            _ => {}
        }
    }
    title
}

/// Which rows of a log are still part of the chat. Going back to before a
/// message leaves a `last-prompt` row saying so; everything from that
/// message up to that row was dropped. A message from before the part of
/// the log read drops all of it up to there.
fn kept_after_rewinds(rows: &[Value]) -> Vec<bool> {
    let mut kept = vec![true; rows.len()];
    for (at, row) in rows.iter().enumerate() {
        let rewound = str_at(row, "type") == "last-prompt"
            && row.get("rewound") == Some(&Value::Bool(true));
        let cut = str_at(row, "cutUuid");
        if !rewound || cut.is_empty() {
            continue;
        }
        let from = rows[..at]
            .iter()
            .rposition(|row| str_at(row, "uuid") == cut)
            .unwrap_or(0);
        kept[from..at].fill(false);
    }
    kept
}

fn rewind_files_request(request: &str, message: &str) -> String {
    json!({
        "type": "control_request",
        "request_id": request,
        "request": {"subtype": "rewind_files", "user_message_id": message},
    })
    .to_string()
}

fn rewind_conversation_request(request: &str, message: &str, last_seen: Option<&str>) -> String {
    let mut ask = json!({"subtype": "rewind_conversation", "target_message_uuid": message});
    if let Some(last_seen) = last_seen {
        ask["last_seen_user_message_uuid"] = json!(last_seen);
    }
    json!({"type": "control_request", "request_id": request, "request": ask}).to_string()
}

/// What a trial run of putting the files back says it would undo, if it
/// can and anything would change.
fn files_since(response: &Value) -> Option<FilesSince> {
    let answer = response.get("response")?;
    if str_at(response, "subtype") != "success" || answer.get("canRewind") != Some(&Value::Bool(true)) {
        return None;
    }
    let files = answer.get("filesChanged").and_then(Value::as_array)?.len();
    (files > 0).then(|| FilesSince {
        files,
        insertions: answer.get("insertions").and_then(Value::as_u64).unwrap_or(0),
        deletions: answer.get("deletions").and_then(Value::as_u64).unwrap_or(0),
    })
}

/// Why Claude Code would not go back, in its own words where it gave any.
/// Whether going back was refused only because a turn is running, or
/// about to with messages waiting, which stopping it clears.
fn busy(response: &Value) -> bool {
    let answer = response.get("response").unwrap_or(&Value::Null);
    matches!(
        str_at(answer, "reason"),
        "turn_running" | "commands_queued" | "prompt_pending"
    )
}

fn refusal(response: &Value) -> String {
    let answer = response.get("response").unwrap_or(&Value::Null);
    let said = [
        answer.get("error"),
        response.get("error"),
        answer.get("reason"),
    ]
    .into_iter()
    .flatten()
    .find_map(Value::as_str)
    .filter(|text| !text.trim().is_empty());
    match said {
        Some("stale target") | Some("stale_target") => {
            "the chat moved on since this page last heard from it".into()
        }
        Some(text) => text.to_string(),
        None => "Claude Code didn't say why".into(),
    }
}

/// What the person typed, from a `user` line of a log, leaving out what
/// Claude Code wraps around it or adds by itself.
fn said_by_person(value: &Value) -> Option<Update> {
    let content = value.pointer("/message/content")?;
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| str_at(block, "type") == "text")
            .map(|block| str_at(block, "text"))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if text.starts_with("[Request interrupted") {
        return Some(Update::Notice {
            error: false,
            text: "Stopped".into(),
        });
    }
    if let Some(command) = tag(text, "command-name") {
        let args = tag(text, "command-args").unwrap_or_default();
        return Some(Update::User(format!("{command} {args}").trim().to_string()));
    }
    if text.starts_with('<') || text.starts_with("Caveat:") {
        return None;
    }
    Some(Update::User(text.to_string()))
}

/// The text inside `<name>…</name>`.
fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    Some(text[start..end].trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_ask_for_thinking_chrome_and_resume() {
        let args = arguments(Some("abc"), Extras::ALL);
        let joined = args.join(" ");
        assert!(joined.contains("--thinking-display summarized --chrome"), "{joined}");
        assert!(joined.ends_with("--resume abc"), "{joined}");
        let plain = arguments(None, Extras::default());
        assert!(!plain.iter().any(|arg| arg == THINKING_FLAG || arg == CHROME_FLAG));
    }

    #[test]
    fn what_an_older_claude_code_refuses_is_not_asked_for_again() {
        let mut extras = Extras::ALL;
        assert!(!extras.drop_refused("Not logged in"));
        assert_eq!(extras, Extras::ALL);
        // It names one at a time, and is started again after each.
        assert!(extras.drop_refused("error: unknown option '--chrome'"));
        assert_eq!(extras, Extras { summaries: true, chrome: false });
        assert!(!extras.drop_refused("error: unknown option '--chrome'"));
        assert!(extras.drop_refused("error: unknown option '--thinking-display'"));
        assert_eq!(extras, Extras::default());
    }
    use crate::agent::transcript::{Entry, ToolStatus, Transcript};

    fn run(lines: &[&str]) -> (Transcript, Vec<String>) {
        let mut claude = Claude::new(PathBuf::from("/work"));
        let mut transcript = Transcript::default();
        let mut replies = Vec::new();
        for line in lines {
            let (updates, sent) = claude.read_line(line);
            replies.extend(sent);
            for update in updates {
                transcript.apply(update);
            }
        }
        (transcript, replies)
    }

    #[test]
    fn a_streamed_reply_ends_as_one_entry() {
        let (transcript, _) = run(&[
            r#"{"type":"system","subtype":"init","session_id":"s1","model":"claude-x"}"#,
            r#"{"type":"stream_event","event":{"type":"message_start","message":{"id":"m1"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Let me see"}}}"#,
            r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"thinking","thinking":""}]}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_stop","index":0}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"I ed"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"ited it."}}}"#,
            r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"I edited it."}]}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_stop","index":1}}"#,
            r#"{"type":"result","subtype":"success","duration_ms":4200,"total_cost_usd":0.05,"is_error":false}"#,
        ]);
        assert_eq!(transcript.entries.len(), 3);
        assert!(
            matches!(&transcript.entries[0], Entry::Thinking(t) if t.text == "Let me see" && !t.streaming)
        );
        assert!(
            matches!(&transcript.entries[1], Entry::Text(t) if t.text == "I edited it." && !t.streaming)
        );
        assert!(
            matches!(&transcript.entries[2], Entry::TurnEnd(end) if end.seconds == Some(4.2) && end.cost == Some(0.05))
        );
    }

    #[test]
    fn edits_show_their_change() {
        let (transcript, _) = run(&[
            r#"{"type":"stream_event","event":{"type":"message_start","message":{"id":"m2"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t1","name":"Write","input":{}}}}"#,
            r#"{"type":"assistant","message":{"id":"m2","content":[{"type":"tool_use","id":"t1","name":"Write","input":{"file_path":"/work/hello.txt","content":"hello world\nbye\n"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"tool_use_id":"t1","type":"tool_result","content":"updated"}]},"tool_use_result":{"type":"update","filePath":"/work/hello.txt","originalFile":"hi\n","structuredPatch":[{"oldStart":1,"oldLines":1,"newStart":1,"newLines":2,"lines":["-hi","+hello world","+bye"]}]}}"#,
        ]);
        assert_eq!(transcript.entries.len(), 1);
        // What the file held before is kept, to show the change in the file.
        let edits = transcript.edits_to(Path::new("/work/hello.txt"));
        assert_eq!(edits.original.as_deref(), Some("hi\n"));
        assert_eq!(edits.diffs.len(), 1);
        let Entry::Tool(tool) = &transcript.entries[0] else {
            panic!("not a tool")
        };
        assert_eq!(tool.subject, "hello.txt");
        assert_eq!(tool.status, ToolStatus::Done);
        let diff = tool.diff.as_ref().unwrap();
        assert_eq!((diff.added, diff.removed), (2, 1));
        assert!(tool.output.is_empty());
    }

    #[test]
    fn a_created_file_held_nothing_before_and_a_failed_edit_says_nothing() {
        let report = serde_json::json!({"type": "create", "originalFile": null});
        assert_eq!(original("Write", true, Some(&report)).as_deref(), Some(""));
        let report = serde_json::json!({"originalFile": "a\n", "structuredPatch": []});
        assert_eq!(original("Edit", true, Some(&report)).as_deref(), Some("a\n"));
        assert_eq!(original("Edit", false, Some(&report)), None);
        assert_eq!(original("Read", true, Some(&report)), None);
        assert_eq!(original("Edit", true, Some(&serde_json::json!({"originalFile": null}))), None);
    }

    #[test]
    fn commands_keep_their_output_and_failures() {
        let (transcript, _) = run(&[
            r#"{"type":"assistant","message":{"id":"m3","content":[{"type":"tool_use","id":"t2","name":"Bash","input":{"command":"cargo test","description":"Run the tests"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"tool_use_id":"t2","type":"tool_result","content":"1 failed","is_error":true}]}}"#,
        ]);
        let Entry::Tool(tool) = &transcript.entries[0] else {
            panic!("not a tool")
        };
        assert_eq!(tool.kind, ToolKind::Command);
        assert_eq!(tool.subject, "cargo test");
        assert_eq!(tool.detail, "Run the tests");
        assert_eq!(tool.status, ToolStatus::Failed);
        assert_eq!(tool.output, "1 failed");
    }

    #[test]
    fn sub_agent_steps_count_toward_their_task() {
        let (transcript, _) = run(&[
            r#"{"type":"assistant","message":{"id":"m4","content":[{"type":"tool_use","id":"task","name":"Task","input":{"description":"Find the bug","subagent_type":"Explore"}}]}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"task","message":{"id":"x","content":[{"type":"tool_use","id":"s1","name":"Read","input":{}}]}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"task","message":{"id":"x","content":[{"type":"tool_use","id":"s2","name":"Read","input":{}}]}}"#,
        ]);
        assert_eq!(transcript.entries.len(), 1);
        assert!(matches!(&transcript.entries[0], Entry::Tool(t) if t.steps == 2 && t.subject == "Find the bug"));
    }

    #[test]
    fn tool_requests_are_asked_and_answered() {
        let mut claude = Claude::new(PathBuf::from("/work"));
        let (updates, replies) = claude.read_line(
            r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"rm -rf build"},"permission_suggestions":[{"type":"addRules"}]}}"#,
        );
        assert!(replies.is_empty());
        let [Update::Ask(ask)] = updates.as_slice() else {
            panic!("no question: {updates:?}")
        };
        assert_eq!(ask.title, "Allow Bash?");
        assert_eq!(ask.detail, "rm -rf build");
        let labels: Vec<&str> = ask.choices.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["Allow", "Always allow", "Deny"]);

        let sent = claude.answer("r1", Answer::AlwaysAllow, &[]);
        let reply: Value = serde_json::from_str(&sent[0]).unwrap();
        assert_eq!(reply["response"]["request_id"], "r1");
        assert_eq!(reply["response"]["response"]["behavior"], "allow");
        assert_eq!(
            reply["response"]["response"]["updatedInput"]["command"],
            "rm -rf build"
        );
        assert!(reply["response"]["response"]["updatedPermissions"].is_array());
        // Answering twice sends nothing.
        assert!(claude.answer("r1", Answer::Deny, &[]).is_empty());
    }

    #[test]
    fn questions_send_back_the_options_picked() {
        let mut claude = Claude::new(PathBuf::from("/work"));
        let (updates, _) = claude.read_line(
            r#"{"type":"control_request","request_id":"q","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Which color?","header":"Color","options":[{"label":"Red"},{"label":"Blue"}],"multiSelect":false}]}}}"#,
        );
        let [Update::Ask(ask)] = updates.as_slice() else {
            panic!("no question")
        };
        assert_eq!(ask.questions[0].options, ["Red", "Blue"]);
        let sent = claude.answer("q", Answer::Allow, &[("Which color?".into(), "Blue".into())]);
        let reply: Value = serde_json::from_str(&sent[0]).unwrap();
        assert_eq!(
            reply["response"]["response"]["updatedInput"]["answers"]["Which color?"],
            "Blue"
        );
    }

    #[test]
    fn other_requests_are_refused_at_once() {
        let mut claude = Claude::new(PathBuf::from("/work"));
        let (updates, replies) = claude.read_line(
            r#"{"type":"control_request","request_id":"h","request":{"subtype":"hook_callback"}}"#,
        );
        assert!(updates.is_empty());
        let reply: Value = serde_json::from_str(&replies[0]).unwrap();
        assert_eq!(reply["response"]["subtype"], "error");
        assert_eq!(reply["response"]["request_id"], "h");
    }

    /// The context counts among `updates`, in order.
    fn usages(updates: &[Update]) -> Vec<(u64, Option<u64>)> {
        updates
            .iter()
            .filter_map(|update| match update {
                Update::Usage { tokens, window } => Some((*tokens, *window)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn how_full_the_context_is_is_asked_at_the_start_and_after_each_turn() {
        let mut claude = Claude::new(PathBuf::from("/work"));
        let sent = claude.start(None, None);
        let asked: Value = serde_json::from_str(&sent[1]).unwrap();
        assert_eq!(asked["request"]["subtype"], "get_context_usage");
        assert_eq!(asked["request"]["detail"], "summary");
        let id = asked["request_id"].as_str().unwrap().to_string();

        // The answer gives the count and the window.
        let answer = json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": id, "response": {
                "totalTokens": 21_000, "maxTokens": 1_000_000, "rawMaxTokens": 1_000_000, "percentage": 2.1,
            }},
        });
        let (updates, _) = claude.read_line(&answer.to_string());
        assert_eq!(usages(&updates), [(21_000, Some(1_000_000))]);
        // An answer to some other question is not taken for it.
        let (updates, _) = claude.read_line(&answer.to_string());
        assert!(usages(&updates).is_empty());

        // While a turn runs, each reply's own count, without a window.
        let start = r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_start","message":{"id":"m1","usage":{"input_tokens":2,"cache_creation_input_tokens":10388,"cache_read_input_tokens":13500,"output_tokens":16}}}}"#;
        let (updates, _) = claude.read_line(start);
        assert_eq!(usages(&updates), [(23_906, None)]);
        let delta = r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_delta","usage":{"input_tokens":2,"cache_creation_input_tokens":10388,"cache_read_input_tokens":13500,"output_tokens":85}}}"#;
        let (updates, _) = claude.read_line(delta);
        assert_eq!(usages(&updates), [(23_975, None)]);
        // A final count with only what was written is no count of the context.
        let (updates, _) = claude.read_line(r#"{"type":"stream_event","event":{"type":"message_delta","usage":{"output_tokens":85}}}"#);
        assert!(usages(&updates).is_empty());
        // A sub-agent's replies fill its own context, not the chat's.
        let (updates, _) = claude.read_line(r#"{"type":"assistant","parent_tool_use_id":"task","message":{"id":"s","usage":{"input_tokens":900,"output_tokens":5},"content":[]}}"#);
        assert!(usages(&updates).is_empty());

        // At the turn's end: the window from the result, and the question again.
        let result = r#"{"type":"result","subtype":"success","duration_ms":10,"modelUsage":{"claude-haiku-5-5":{"contextWindow":200000},"claude-sonnet-5-5":{"contextWindow":1000000}}}"#;
        let (updates, replies) = claude.read_line(result);
        assert_eq!(usages(&updates), [(23_975, Some(1_000_000))]);
        let asked: Value = serde_json::from_str(&replies[0]).unwrap();
        assert_eq!(asked["request"]["subtype"], "get_context_usage");
        assert_ne!(asked["request_id"].as_str().unwrap(), id);
    }

    #[test]
    fn the_models_on_offer_and_the_one_running_are_asked_for_at_the_start() {
        let mut claude = Claude::new(PathBuf::from("/work"));
        let sent = claude.start(None, None);
        let (initialize, initialize_id) = asked(&sent[0]);
        assert_eq!(initialize["subtype"], "initialize");
        let (settings, settings_id) = asked(sent.last().unwrap());
        assert_eq!(settings["subtype"], "get_settings");

        let (updates, _) = claude.read_line(&answer(
            &initialize_id,
            "success",
            json!({"models": [
                {"value": "default", "resolvedModel": "claude-opus-5-5", "displayName": "Default (recommended)", "description": "Opus 5.5 · Best"},
                {"value": "opus", "resolvedModel": "claude-opus-5-5", "displayName": "Opus 5.5", "description": "For complex work"},
                {"value": "claude-opus-4-8", "displayName": "Opus 4.8", "description": "Older", "overflow": true},
            ]}),
        ));
        assert_eq!(
            updates,
            [Update::Models(vec![
                Model {
                    id: "opus".into(),
                    resolved: "claude-opus-5-5".into(),
                    name: "Opus 5.5".into(),
                    description: "For complex work".into(),
                    more: false,
                    ..Default::default()
                },
                Model {
                    id: "claude-opus-4-8".into(),
                    resolved: "claude-opus-4-8".into(),
                    name: "Opus 4.8".into(),
                    description: "Older".into(),
                    more: true,
                    ..Default::default()
                },
            ])]
        );
        let (updates, _) = claude.read_line(&answer(
            &settings_id,
            "success",
            json!({"effective": {"model": "opus"}, "applied": {"model": "claude-opus-5-5", "effort": "high"}}),
        ));
        assert_eq!(
            updates,
            [Update::Model("claude-opus-5-5".into()), Update::Effort("high".into())]
        );
    }

    #[test]
    fn the_levels_a_model_thinks_at_come_with_it() {
        let offered = models_offered(&json!({"models": [
            {"value": "opus", "displayName": "Opus", "supportsEffort": true, "supportedEffortLevels": ["low", "high", "max"]},
            {"value": "haiku", "displayName": "Haiku", "supportsEffort": false, "supportedEffortLevels": ["low"]},
            {"value": "sonnet", "displayName": "Sonnet"},
        ]}));
        assert_eq!(offered[0].efforts, ["low", "high", "max"]);
        assert!(offered[1].efforts.is_empty());
        assert!(offered[2].efforts.is_empty());
        // Claude Code doesn't say which level is a model's own.
        assert!(offered.iter().all(|model| model.default_effort.is_none()));
    }

    #[test]
    fn a_picked_level_is_set_and_then_checked() {
        let mut claude = Claude::new(PathBuf::from("/work"));
        // Started with a level picked earlier: set before anything is said.
        let sent = claude.start(None, Some("xhigh"));
        let (set, set_id) = asked(sent.last().unwrap());
        assert_eq!(set, json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": "xhigh"}}));
        assert!(!sent.iter().any(|line| line.contains("get_settings")));

        // Once set, how hard it thinks is asked.
        let (updates, replies) = claude.read_line(&answer(&set_id, "success", json!({})));
        assert!(updates.is_empty());
        let (settings, settings_id) = asked(&replies[0]);
        assert_eq!(settings["subtype"], "get_settings");
        let (updates, _) = claude.read_line(&answer(
            &settings_id,
            "success",
            json!({"applied": {"model": "claude-opus-5-5", "effort": "xhigh"}}),
        ));
        assert_eq!(
            updates,
            [Update::Model("claude-opus-5-5".into()), Update::Effort("xhigh".into())]
        );

        // None goes back to the model's own level.
        let (reset, _) = asked(&claude.set_effort(None)[0]);
        assert_eq!(reset["settings"], json!({"effortLevel": null}));

        // A refusal says why, and still asks how hard it thinks.
        let (_, refused_id) = asked(&claude.set_effort(Some("max"))[0]);
        let refused = json!({
            "type": "control_response",
            "response": {"subtype": "error", "request_id": refused_id, "error": "Not allowed"},
        });
        let (updates, replies) = claude.read_line(&refused.to_string());
        assert_eq!(
            updates,
            [Update::Notice {
                error: true,
                text: "Couldn't set thinking to Max: Not allowed".into(),
            }]
        );
        assert!(replies[0].contains("get_settings"));
    }

    #[test]
    fn a_picked_model_is_switched_to_and_then_checked() {
        let mut claude = Claude::new(PathBuf::from("/work"));
        // Started with a model picked earlier: switched to before anything else.
        let sent = claude.start(Some("sonnet"), None);
        let (switch, switch_id) = asked(sent.last().unwrap());
        assert_eq!(switch, json!({"subtype": "set_model", "model": "sonnet"}));
        assert!(!sent.iter().any(|line| line.contains("get_settings")));

        // Once switched, which model runs is asked.
        let (updates, replies) = claude.read_line(&answer(&switch_id, "success", json!({})));
        assert!(updates.is_empty());
        let (settings, settings_id) = asked(&replies[0]);
        assert_eq!(settings["subtype"], "get_settings");
        let (updates, _) = claude.read_line(&answer(
            &settings_id,
            "success",
            json!({"applied": {"model": "claude-sonnet-5-5"}}),
        ));
        assert_eq!(updates, [Update::Model("claude-sonnet-5-5".into())]);

        // A refusal says why, and still asks what runs.
        let (_, refused_id) = asked(&claude.set_model("nonsense")[0]);
        let refused = json!({
            "type": "control_response",
            "response": {"subtype": "error", "request_id": refused_id, "error": "Unknown model"},
        });
        let (updates, replies) = claude.read_line(&refused.to_string());
        assert_eq!(
            updates,
            [Update::Notice {
                error: true,
                text: "Couldn't switch to nonsense: Unknown model".into(),
            }]
        );
        assert!(replies[0].contains("get_settings"));
    }

    /// The request a line Nexus sent asks, and its id.
    fn asked(line: &str) -> (Value, String) {
        let sent: Value = serde_json::from_str(line).unwrap();
        let id = sent["request_id"].as_str().unwrap_or_default().to_string();
        (sent["request"].clone(), id)
    }

    fn answer(id: &str, subtype: &str, response: Value) -> String {
        json!({
            "type": "control_response",
            "response": {"subtype": subtype, "request_id": id, "response": response, "error": "No file checkpoint found for this message."},
        })
        .to_string()
    }

    #[test]
    fn the_commands_for_slash_come_with_the_handshake_and_keep_up_with_skills() {
        let mut claude = Claude::new(PathBuf::from("/work"));
        let (_, id) = asked(&claude.start(None, None)[0]);
        let (updates, _) = claude.read_line(&answer(
            &id,
            "success",
            json!({"commands": [
                {"name": "compact", "description": "Free up context", "argumentHint": "<optional custom summarization instructions>", "builtin": true},
                {"name": "code-review", "description": "Review the current diff, or a PR, at length", "menuDescription": "Review the current diff or a PR for bugs", "argumentHint": "[low|high]", "aliases": ["review"]},
                {"name": "__remote-workflow", "description": "Plumbing", "argumentHint": ""},
                {"name": "pdf", "description": "Read and write PDFs", "argumentHint": "", "aliases": ["anthropic-skills:pdf"]},
            ]}),
        ));
        let listed = vec![
            Command::new("compact", "<optional custom summarization instructions>", "Free up context"),
            Command {
                aliases: vec!["review".into()],
                ..Command::new("code-review", "[low|high]", "Review the current diff or a PR for bugs")
            },
            Command {
                aliases: vec!["anthropic-skills:pdf".into()],
                ..Command::new("pdf", "", "Read and write PDFs")
            },
        ];
        assert!(updates.contains(&Update::Commands(listed.clone())));
        let init = |names: &[&str]| {
            json!({"type": "system", "subtype": "init", "session_id": "s1", "slash_commands": names}).to_string()
        };
        let commands = |updates: Vec<Update>| -> Vec<Vec<Command>> {
            updates
                .into_iter()
                .filter_map(|update| match update {
                    Update::Commands(commands) => Some(commands),
                    _ => None,
                })
                .collect()
        };
        // A turn's start names them too, some by another of their names.
        let (updates, _) = claude.read_line(&init(&["compact", "code-review", "__remote-workflow", "anthropic-skills:pdf"]));
        assert!(commands(updates).is_empty());
        // A skill added since is listed by its name alone.
        let (updates, _) = claude.read_line(&init(&["compact", "code-review", "anthropic-skills:pdf", "deploy"]));
        let mut more = listed;
        more.push(Command::new("deploy", "", ""));
        assert_eq!(commands(updates), [more]);
    }

    #[test]
    fn the_model_and_thinking_are_asked_for_again_after_a_command() {
        let mut claude = Claude::new(PathBuf::from("/work"));
        let result = r#"{"type":"result","subtype":"success","is_error":false,"session_id":"s1"}"#;
        let settings = |replies: &[String]| replies.iter().any(|line| asked(line).0["subtype"] == "get_settings");
        claude.send("hi", "m-1");
        assert!(!settings(&claude.read_line(result).1));
        claude.send("/effort high", "m-2");
        assert!(settings(&claude.read_line(result).1));
        assert!(!settings(&claude.read_line(result).1));
    }

    #[test]
    fn a_message_goes_out_under_the_id_nexus_gave_it() {
        let mut claude = Claude::new(PathBuf::from("/work"));
        let sent: Value = serde_json::from_str(&claude.send("hi", "m-1")[0]).unwrap();
        assert_eq!(sent["uuid"], "m-1");
        assert_eq!(sent["message"]["content"][0]["text"], "hi");
    }

    #[test]
    fn going_back_puts_the_files_back_and_then_the_conversation() {
        let mut claude = Claude::new(PathBuf::from("/work"));
        let sent = claude.rewind("m-2", Some("m-3"), true);
        let (request, id) = asked(&sent[0]);
        assert_eq!(request, json!({"subtype": "rewind_files", "user_message_id": "m-2"}));

        // The files are back: now the conversation, told the latest message
        // seen so it can tell nothing was missed.
        let (updates, replies) = claude.read_line(&answer(&id, "success", json!({"canRewind": true})));
        assert!(updates.is_empty());
        let (request, id) = asked(&replies[0]);
        assert_eq!(request["subtype"], "rewind_conversation");
        assert_eq!(request["target_message_uuid"], "m-2");
        assert_eq!(request["last_seen_user_message_uuid"], "m-3");

        let (updates, _) = claude.read_line(&answer(&id, "success", json!({"rewound": true})));
        assert_eq!(updates, [Update::Rewound(Ok(()))]);
    }

    #[test]
    fn going_back_that_cannot_be_done_says_why() {
        // Files with no checkpoint stop it before the conversation changes.
        let mut claude = Claude::new(PathBuf::from("/work"));
        let (_, id) = asked(&claude.rewind("m-2", None, true)[0]);
        let (updates, replies) = claude.read_line(&answer(&id, "error", Value::Null));
        assert!(replies.is_empty());
        assert_eq!(
            updates,
            [Update::Rewound(Err(
                "The files couldn't be put back: No file checkpoint found for this message.".into()
            ))]
        );

        // A conversation that moved on is refused in words of its own.
        let (request, id) = asked(&claude.rewind("m-2", Some("m-1"), false)[0]);
        assert_eq!(request["subtype"], "rewind_conversation");
        let refused = json!({"rewound": false, "error": "stale target", "reason": "stale_target"});
        let (updates, _) = claude.read_line(&answer(&id, "success", refused));
        assert_eq!(
            updates,
            [Update::Rewound(Err("the chat moved on since this page last heard from it".into()))]
        );
    }

    #[test]
    fn going_back_refused_for_a_running_turn_waits_for_it_to_stop() {
        // As Claude Code 2.1.340 answers while a turn runs, or messages wait.
        for reason in ["turn_running", "commands_queued"] {
            let mut claude = Claude::new(PathBuf::from("/work"));
            let (_, id) = asked(&claude.rewind("m-2", Some("m-2"), false)[0]);
            let refused = json!({
                "rewound": false,
                "prefillText": null,
                "error": reason.replace('_', " "),
                "reason": reason,
            });
            let (updates, replies) = claude.read_line(&answer(&id, "success", refused));
            assert_eq!(updates, [Update::RewindBusy], "{reason}");
            assert!(replies.is_empty());
        }

        // Refused after the files went back: the conversation is still busy.
        let mut claude = Claude::new(PathBuf::from("/work"));
        let (_, id) = asked(&claude.rewind("m-2", None, true)[0]);
        let (_, replies) = claude.read_line(&answer(&id, "success", json!({"canRewind": true})));
        let (_, id) = asked(&replies[0]);
        let refused = json!({"rewound": false, "error": "turn running", "reason": "turn_running"});
        let (updates, _) = claude.read_line(&answer(&id, "success", refused));
        assert_eq!(updates, [Update::RewindBusy]);
    }

    #[test]
    fn a_turn_claude_code_starts_by_itself_is_working() {
        // A task in the background finished: no message was sent, but a
        // turn begins.
        let (transcript, _) = run(&[
            r#"{"type":"system","subtype":"task_notification","task_id":"b1","status":"completed"}"#,
            r#"{"type":"system","subtype":"init","session_id":"s1","model":"claude-x"}"#,
        ]);
        assert!(transcript.working);

        let (transcript, _) = run(&[
            r#"{"type":"system","subtype":"init","session_id":"s1","model":"claude-x"}"#,
            r#"{"type":"result","subtype":"success","duration_ms":10,"is_error":false}"#,
        ]);
        assert!(!transcript.working);
    }

    #[test]
    fn a_trial_run_says_which_files_going_back_would_undo() {
        let mut claude = Claude::new(PathBuf::from("/work"));
        let (request, id) = asked(&claude.preview_files("m-2")[0]);
        assert_eq!(request["dry_run"], true);
        let changed = json!({"canRewind": true, "filesChanged": ["/work/a.rs", "/work/b.rs"], "insertions": 7, "deletions": 2});
        let (updates, _) = claude.read_line(&answer(&id, "success", changed));
        assert_eq!(
            updates,
            [Update::FilesSince {
                message: "m-2".into(),
                files: Some(FilesSince { files: 2, insertions: 7, deletions: 2 }),
            }]
        );

        // Nothing to put back, or no way to.
        let (_, id) = asked(&claude.preview_files("m-1")[0]);
        let (updates, _) = claude.read_line(&answer(&id, "success", json!({"canRewind": false})));
        assert_eq!(updates, [Update::FilesSince { message: "m-1".into(), files: None }]);
    }

    #[test]
    fn a_resumed_chat_leaves_out_what_going_back_dropped() {
        let log = [
            r#"{"type":"user","uuid":"u1","message":{"role":"user","content":"First"}}"#,
            r#"{"type":"assistant","uuid":"a1","parentUuid":"u1","message":{"id":"m1","content":[{"type":"text","text":"One"}]}}"#,
            r#"{"type":"user","uuid":"u2","parentUuid":"a1","message":{"role":"user","content":"Second"}}"#,
            r#"{"type":"assistant","uuid":"a2","parentUuid":"u2","message":{"id":"m2","content":[{"type":"text","text":"Two"}]}}"#,
            r#"{"type":"ai-title","aiTitle":"Counting"}"#,
            r#"{"type":"last-prompt","lastPrompt":"Second","leafUuid":"a1","rewound":true,"cutUuid":"u2"}"#,
            r#"{"type":"user","uuid":"u3","parentUuid":"a1","message":{"role":"user","content":"Second, changed"}}"#,
            r#"{"type":"assistant","uuid":"a3","parentUuid":"u3","message":{"id":"m3","content":[{"type":"text","text":"Three"}]}}"#,
        ]
        .join("\n");
        let mut updates = Vec::new();
        let title = read_history(&log, Path::new("/work"), &mut updates);
        let mut transcript = Transcript::default();
        for update in updates {
            transcript.apply(update);
        }
        let said: Vec<String> = transcript
            .entries
            .iter()
            .map(|entry| match entry {
                Entry::User(text) => format!("user {text}"),
                Entry::Text(text) => format!("reply {}", text.text),
                _ => "other".into(),
            })
            .collect();
        assert_eq!(said, ["user First", "reply One", "user Second, changed", "reply Three"]);
        // Each message is named, so it can be gone back to in turn.
        assert_eq!(transcript.user_id(0), Some("u1"));
        assert_eq!(transcript.user_id(2), Some("u3"));
        // A title written in the part dropped still names the chat.
        assert_eq!(title.as_deref(), Some("Counting"));
    }

    #[test]
    fn a_resumed_chat_shows_how_full_its_context_was() {
        let log = [
            r#"{"type":"assistant","message":{"id":"a","usage":{"input_tokens":5,"cache_read_input_tokens":40000,"output_tokens":300},"content":[{"type":"text","text":"One"}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"id":"s","usage":{"input_tokens":90000,"output_tokens":1},"content":[]}}"#,
            r#"{"type":"assistant","message":{"id":"e","model":"<synthetic>","usage":{"input_tokens":0,"output_tokens":0},"content":[{"type":"text","text":"API error"}]}}"#,
        ]
        .join("\n");
        let mut updates = Vec::new();
        read_history(&log, Path::new("/work"), &mut updates);
        assert_eq!(usages(&updates), [(40_305, None)]);
    }

    #[test]
    fn history_reads_what_was_said_and_done() {
        let log = [
            r#"{"type":"user","message":{"role":"user","content":"Fix the login bug"}}"#,
            r#"{"type":"user","isMeta":true,"message":{"content":"meta"}}"#,
            r#"{"type":"user","message":{"content":"<command-name>/compact</command-name><command-args></command-args>"}}"#,
            r#"{"type":"user","message":{"content":"<system-reminder>x</system-reminder>"}}"#,
            r#"{"type":"assistant","uuid":"u1","message":{"id":"m","content":[{"type":"thinking","thinking":"","signature":"s"}]}}"#,
            r#"{"type":"assistant","uuid":"u2","message":{"id":"m","content":[{"type":"tool_use","id":"t","name":"Edit","input":{"file_path":"/work/a.rs","old_string":"a","new_string":"b"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"tool_use_id":"t","type":"tool_result","content":"ok"}]},"toolUseResult":{"filePath":"/work/a.rs","structuredPatch":[{"oldStart":4,"newStart":4,"lines":["-a","+b"]}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"id":"z","content":[{"type":"text","text":"side"}]}}"#,
            r#"{"type":"assistant","uuid":"u3","message":{"id":"m","content":[{"type":"text","text":"Fixed."}]}}"#,
            r#"{"type":"system","subtype":"turn_duration","durationMs":3000}"#,
            r#"{"type":"ai-title","aiTitle":"Login bug"}"#,
        ]
        .join("\n");
        let mut updates = Vec::new();
        let title = read_history(&log, Path::new("/work"), &mut updates);
        assert_eq!(title.as_deref(), Some("Login bug"));
        let mut transcript = Transcript::default();
        for update in updates {
            transcript.apply(update);
        }
        let kinds: Vec<String> = transcript
            .entries
            .iter()
            .map(|entry| match entry {
                Entry::User(text) => format!("user {text}"),
                Entry::Thinking(_) => "thinking".into(),
                Entry::Tool(tool) => format!(
                    "tool {} +{}",
                    tool.subject,
                    tool.diff.as_ref().map_or(0, |d| d.added)
                ),
                Entry::Text(text) => format!("text {}", text.text),
                Entry::TurnEnd(_) => "end".into(),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "user Fix the login bug",
                "user /compact",
                "thinking",
                "tool a.rs +1",
                "text Fixed.",
                "end"
            ]
        );
    }

    #[test]
    fn mcp_tools_get_readable_names() {
        assert_eq!(shown_name("mcp__github__get_issue"), "github: get_issue");
        assert_eq!(shown_name("Bash"), "Bash");
    }

    #[test]
    fn the_models_alone_are_asked_for_with_the_handshake() {
        let (request, id) = asked(&models_request());
        assert_eq!(request, json!({"subtype": "initialize"}));
        let listed = answer(
            &id,
            "success",
            json!({"models": [
                {"value": "default", "resolvedModel": "claude-opus-5-5", "displayName": "Default"},
                {"value": "haiku", "resolvedModel": "claude-haiku-5-5", "displayName": "Haiku 5.5", "description": "Fast"},
            ]}),
        );
        assert_eq!(
            models_answer(&listed),
            Some(vec![Model {
                id: "haiku".into(),
                resolved: "claude-haiku-5-5".into(),
                name: "Haiku 5.5".into(),
                description: "Fast".into(),
                more: false,
                ..Default::default()
            }])
        );
        // What else it prints on the way is passed over.
        assert_eq!(models_answer(&answer("nexus-1", "success", json!({"models": []}))), None);
        assert_eq!(models_answer(r#"{"type":"system","subtype":"commands_changed"}"#), None);
        assert_eq!(models_answer("not json"), None);
    }

    /// A folder holding `notes.txt`, for the agent to open.
    fn project(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nexus-claude-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("notes.txt"), "one\ntwo\nthree\n").unwrap();
        dir
    }

    /// What Claude Code asks Nexus's MCP server, as it asks it.
    fn mcp(id: &str, message: Value) -> String {
        json!({
            "type": "control_request",
            "request_id": id,
            "request": {"subtype": "mcp_message", "server_name": "nexus", "message": message},
        })
        .to_string()
    }

    /// The JSON-RPC answer sent back to a question for the MCP server.
    fn mcp_answer(reply: &str, id: &str) -> Value {
        let reply: Value = serde_json::from_str(reply).unwrap();
        assert_eq!(reply["type"], "control_response");
        assert_eq!(reply["response"]["subtype"], "success");
        assert_eq!(reply["response"]["request_id"], id);
        reply["response"]["response"]["mcp_response"].clone()
    }

    #[test]
    fn nexus_offers_its_own_server_in_the_handshake() {
        let mut claude = Claude::new(PathBuf::from("/work"));
        claude.offer_tools();
        let (request, _) = asked(&claude.start(None, None)[0]);
        assert_eq!(request["subtype"], "initialize");
        assert_eq!(request["sdkMcpServers"], json!(["nexus"]));

        // A chat on another machine is offered nothing of the kind.
        let mut remote = Claude::new(PathBuf::from("/work"));
        let (request, _) = asked(&remote.start(None, None)[0]);
        assert!(request.get("sdkMcpServers").is_none());
        let (updates, replies) = remote.read_line(&mcp("r1", json!({"jsonrpc": "2.0", "id": 0, "method": "tools/list"})));
        assert!(updates.is_empty());
        let reply: Value = serde_json::from_str(&replies[0]).unwrap();
        assert_eq!(reply["response"]["subtype"], "error");
    }

    #[test]
    fn the_server_lists_open_file_and_opens_what_is_asked() {
        let cwd = project("open");
        let mut claude = Claude::new(cwd.clone());
        claude.offer_tools();

        // The MCP handshake, as Claude Code 2.1.346 makes it.
        let initialize = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}}});
        let (updates, replies) = claude.read_line(&mcp("m1", initialize));
        assert!(updates.is_empty());
        let answer = mcp_answer(&replies[0], "m1");
        assert_eq!(answer["id"], 0);
        assert_eq!(answer["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(answer["result"]["serverInfo"]["name"], "nexus");
        assert!(answer["result"]["capabilities"]["tools"].is_object());

        let (_, replies) = claude.read_line(&mcp("m2", json!({"jsonrpc": "2.0", "method": "notifications/initialized"})));
        let answer = mcp_answer(&replies[0], "m2");
        assert_eq!(answer["result"], json!({}));
        assert!(answer.get("id").is_none());

        let (_, replies) = claude.read_line(&mcp("m3", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})));
        let answer = mcp_answer(&replies[0], "m3");
        assert_eq!(answer["result"]["tools"][0]["name"], "open_file");
        assert_eq!(answer["result"]["tools"][0]["inputSchema"]["required"], json!(["path"]));

        let call = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "open_file", "arguments": {"path": "notes.txt", "line": 2}}});
        let (updates, replies) = claude.read_line(&mcp("m4", call));
        assert_eq!(
            updates,
            [Update::OpenFile(tools::Opening { path: cwd.join("notes.txt"), line: Some(2) })]
        );
        let answer = mcp_answer(&replies[0], "m4");
        assert_eq!(answer["id"], 2);
        assert_eq!(answer["result"]["content"][0]["text"], "Opened notes.txt at line 2 in Nexus.");
        assert!(answer["result"].get("isError").is_none());

        // Nothing there: the agent hears why, and nothing opens.
        let call = json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "open_file", "arguments": {"path": "gone.txt"}}});
        let (updates, replies) = claude.read_line(&mcp("m5", call));
        assert!(updates.is_empty());
        let answer = mcp_answer(&replies[0], "m5");
        assert_eq!(answer["result"]["isError"], true);

        let unknown = json!({"jsonrpc": "2.0", "id": 4, "method": "resources/list"});
        let (_, replies) = claude.read_line(&mcp("m6", unknown));
        assert_eq!(mcp_answer(&replies[0], "m6")["error"]["code"], -32601);
        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn opening_a_file_needs_no_leave_and_shows_as_opened() {
        let mut claude = Claude::new(PathBuf::from("/work"));
        claude.offer_tools();
        let asking = json!({
            "type": "control_request",
            "request_id": "p1",
            "request": {"subtype": "can_use_tool", "tool_name": "mcp__nexus__open_file", "input": {"path": "a.rs"}},
        });
        let (updates, replies) = claude.read_line(&asking.to_string());
        assert!(updates.is_empty(), "no question is shown");
        let reply: Value = serde_json::from_str(&replies[0]).unwrap();
        assert_eq!(reply["response"]["request_id"], "p1");
        assert_eq!(reply["response"]["response"]["behavior"], "allow");
        assert_eq!(reply["response"]["response"]["updatedInput"], json!({"path": "a.rs"}));

        let (transcript, _) = run(&[
            r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"t1","name":"mcp__nexus__open_file","input":{"path":"src/a.rs","line":3}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"Opened src/a.rs at line 3 in Nexus."}]}]}}"#,
        ]);
        let Some(Entry::Tool(tool)) = transcript.entries.last() else {
            panic!("expected a tool row");
        };
        assert_eq!(tool.kind, ToolKind::Open);
        assert_eq!(Path::new(&tool.subject), Path::new("src/a.rs"));
        assert_eq!(tool.detail, "line 3");
        assert_eq!(tool.status, ToolStatus::Done);
        assert!(tool.output.is_empty(), "{}", tool.output);
    }
}
