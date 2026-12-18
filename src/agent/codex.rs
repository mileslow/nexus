//! Codex without its terminal interface: `codex app-server`, which speaks
//! JSON-RPC, one message per line.
//!
//! Nexus starts or resumes a thread, then starts a turn for each message.
//! The server reports each item of a turn (a reply, its reasoning, a
//! command, a change to files) as it starts, grows and completes, and asks
//! before it runs a command or changes files when its settings say to.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::tools;
use super::transcript::{
    Answer, Ask, Choice, FileDiff, Model, Todo, TodoState, Tool, ToolKind, ToolStatus, TurnEnd,
    Update,
};

/// How many past turns of a resumed thread are shown.
const HISTORY_TURNS: u64 = 40;

pub fn arguments() -> Vec<String> {
    vec!["app-server".into()]
}

/// What a request Nexus sent was for, so its answer can be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sent {
    Initialize,
    Thread,
    History,
    Turn,
    /// Going back to before one of the person's messages.
    Revert,
    /// The models on offer.
    Models,
    Other,
}

/// A request from the server waiting on the person.
struct Waiting {
    /// The JSON-RPC id to answer with.
    id: Value,
    /// Whether it is one of the older kinds, answered with other words.
    legacy: bool,
}

pub struct Codex {
    cwd: PathBuf,
    /// The thread to resume rather than start.
    resume: Option<String>,
    /// Whether the resumed thread's past turns are still to be shown: not
    /// when it is carried on in a page that already shows them.
    wants_history: bool,
    next_id: u64,
    sent: HashMap<u64, Sent>,
    thread: Option<String>,
    /// The turn in progress, which more messages can join.
    turn: Option<String>,
    /// Messages typed before the thread was ready.
    queued: Vec<String>,
    waiting: HashMap<String, Waiting>,
    /// How many times the thread has been asked to open.
    open_attempts: u32,
    /// The past turn whose messages are being read, which names them.
    history_turn: Option<String>,
    /// The model picked for the chat, which each turn is started with.
    model: Option<String>,
    /// How hard it was asked to think, which each turn is started with too.
    effort: Option<String>,
    /// Whether it is offered Nexus's own tools, which work only on the
    /// files of this machine.
    tools: bool,
}

/// How many times to ask for a thread that another program still has open,
/// as when a chat moves between a terminal and a page, before giving up.
const OPEN_ATTEMPTS: u32 = 10;

impl Codex {
    pub fn new(cwd: PathBuf, resume: Option<String>) -> Self {
        Codex {
            cwd,
            resume,
            wants_history: true,
            next_id: 0,
            sent: HashMap::new(),
            thread: None,
            turn: None,
            queued: Vec::new(),
            waiting: HashMap::new(),
            open_attempts: 0,
            history_turn: None,
            model: None,
            effort: None,
            tools: false,
        }
    }

    /// Offers it Nexus's own tools, such as opening a file in the viewer.
    /// A thread is given them when it starts, and keeps them when resumed.
    pub fn offer_tools(&mut self) {
        self.tools = true;
    }

    /// The folder it turned out to run in, learned before its thread is
    /// asked for: the thread is opened there, and paths shown from there.
    pub fn set_cwd(&mut self, cwd: PathBuf) {
        self.cwd = cwd;
    }

    /// The thread's past turns are already on the page, as when the agent
    /// is started again to carry a chat on: they are not asked for again.
    pub fn skip_history(&mut self) {
        self.wants_history = false;
    }

    /// Asks for the thread: the one being resumed, or a new one.
    fn open_thread(&mut self) -> String {
        self.open_attempts += 1;
        let cwd = self.cwd.to_string_lossy().into_owned();
        let mut params = json!({"cwd": cwd});
        if let Some(model) = &self.model {
            params["model"] = json!(model);
        }
        match self.resume.clone() {
            Some(thread) => {
                params["threadId"] = json!(thread);
                params["excludeTurns"] = json!(true);
                self.request("thread/resume", params, Sent::Thread)
            }
            None => {
                if self.tools {
                    params["dynamicTools"] = tools::codex_tools();
                }
                self.request("thread/start", params, Sent::Thread)
            }
        }
    }

    /// Asks again for what was refused for now.
    pub fn retry(&mut self) -> Vec<String> {
        if self.thread.is_none() {
            vec![self.open_thread()]
        } else {
            Vec::new()
        }
    }

    fn request(&mut self, method: &str, params: Value, kind: Sent) -> String {
        self.next_id += 1;
        self.sent.insert(self.next_id, kind);
        json!({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params})
            .to_string()
    }

    /// The first thing to send, with the `model` to run on and the
    /// `effort` to think with, where they were picked.
    pub fn start(&mut self, model: Option<&str>, effort: Option<&str>) -> Vec<String> {
        self.model = model.map(str::to_owned);
        self.effort = effort.map(str::to_owned);
        let version = env!("CARGO_PKG_VERSION");
        vec![self.request(
            "initialize",
            json!({
                "clientInfo": {"name": "nexus", "title": "Nexus", "version": version},
                // A thread's own tools are still an experiment of Codex's.
                "capabilities": if self.tools { json!({"experimentalApi": true}) } else { Value::Null },
            }),
            Sent::Initialize,
        )]
    }

    pub fn send(&mut self, text: &str) -> Vec<String> {
        let Some(thread) = self.thread.clone() else {
            self.queued.push(text.to_string());
            return Vec::new();
        };
        // Between turns, its commands are asked for as its own app asks.
        if self.turn.is_none() {
            if let Some(line) = self.command(&thread, text) {
                return vec![line];
            }
        }
        let input = json!([{"type": "text", "text": text, "text_elements": []}]);
        let line = match &self.turn {
            // Said while it works: the turn takes it in as it goes.
            Some(turn) => self.request(
                "turn/steer",
                json!({"threadId": thread, "expectedTurnId": turn, "input": input}),
                Sent::Other,
            ),
            None => {
                let mut params = json!({"threadId": thread, "input": input});
                if let Some(model) = &self.model {
                    params["model"] = json!(model);
                }
                if let Some(effort) = &self.effort {
                    params["effort"] = json!(effort);
                }
                self.request("turn/start", params, Sent::Turn)
            }
        };
        vec![line]
    }

    /// The request that carries out `text`, when it is one of the commands
    /// Codex runs when asked by name rather than by message: `/compact`,
    /// and `/review` of the changes not yet committed, or of what follows
    /// it. Each runs as a turn.
    fn command(&mut self, thread: &str, text: &str) -> Option<String> {
        let text = text.trim();
        let (name, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let rest = rest.trim();
        match name {
            "/compact" if rest.is_empty() => {
                Some(self.request("thread/compact/start", json!({"threadId": thread}), Sent::Turn))
            }
            "/review" => {
                let target = if rest.is_empty() {
                    json!({"type": "uncommittedChanges"})
                } else {
                    json!({"type": "custom", "instructions": rest})
                };
                Some(self.request("review/start", json!({"threadId": thread, "target": target}), Sent::Turn))
            }
            _ => None,
        }
    }

    /// Runs the chat on `model` from the next turn on; a turn under way
    /// keeps the model it started with.
    pub fn set_model(&mut self, model: &str) {
        self.model = Some(model.to_string());
    }

    /// Has the model think at `effort` from the next turn on, or at its
    /// own default for none.
    pub fn set_effort(&mut self, effort: Option<&str>) {
        self.effort = effort.map(str::to_owned);
    }

    /// Goes back to before the turn `turn` began, dropping it and every
    /// turn after. The files are left as they are.
    pub fn rewind(&mut self, turn: &str) -> Vec<String> {
        let Some(thread) = self.thread.clone() else {
            return Vec::new();
        };
        vec![self.request(
            "thread/revert",
            json!({"threadId": thread, "beforeTurnId": turn}),
            Sent::Revert,
        )]
    }

    pub fn interrupt(&mut self) -> Vec<String> {
        match (self.thread.clone(), self.turn.clone()) {
            (Some(thread), Some(turn)) => vec![self.request(
                "turn/interrupt",
                json!({"threadId": thread, "turnId": turn}),
                Sent::Other,
            )],
            _ => Vec::new(),
        }
    }

    pub fn answer(&mut self, request: &str, answer: Answer) -> Vec<String> {
        let Some(waiting) = self.waiting.remove(request) else {
            return Vec::new();
        };
        let decision = match (waiting.legacy, answer) {
            (false, Answer::Allow) => json!("accept"),
            (false, Answer::AlwaysAllow) => json!("acceptForSession"),
            (false, Answer::Deny) => json!("decline"),
            (true, Answer::Allow) => json!("approved"),
            (true, Answer::AlwaysAllow) => json!("approved_for_session"),
            (true, Answer::Deny) => json!({"denied": {"rejection": "The user declined this."}}),
        };
        vec![json!({"jsonrpc": "2.0", "id": waiting.id, "result": {"decision": decision}})
            .to_string()]
    }

    /// Reads one line from the server. Returns what it means, and lines
    /// to send back at once.
    pub fn read_line(&mut self, line: &str) -> (Vec<Update>, Vec<String>) {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return (Vec::new(), Vec::new());
        };
        let mut updates = Vec::new();
        let mut replies = Vec::new();
        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id");
        match (method, id) {
            (Some(method), Some(id)) => self.server_request(method, id, &message, &mut updates, &mut replies),
            (Some(method), None) => {
                let params = message.get("params").unwrap_or(&Value::Null);
                self.notification(method, params, &mut updates);
            }
            (None, Some(id)) => self.response(id, &message, &mut updates, &mut replies),
            (None, None) => {}
        }
        (updates, replies)
    }

    fn response(&mut self, id: &Value, message: &Value, updates: &mut Vec<Update>, replies: &mut Vec<String>) {
        let Some(kind) = id.as_u64().and_then(|id| self.sent.remove(&id)) else {
            return;
        };
        if let Some(error) = message.get("error") {
            let text = str_at(error, "message");
            // Another program is still letting go of the chat.
            if kind == Sent::Thread && text.contains("active writer") && self.open_attempts < OPEN_ATTEMPTS {
                updates.push(Update::RetryLater);
                return;
            }
            if kind == Sent::Revert {
                updates.push(Update::Rewound(Err(text.to_string())));
                return;
            }
            // An older Codex lists no models: the chat runs on as before.
            if kind == Sent::Models {
                return;
            }
            updates.push(Update::Notice {
                error: true,
                text: match kind {
                    Sent::Thread => format!("Codex couldn't open the chat: {text}"),
                    _ => format!("Codex: {text}"),
                },
            });
            if kind == Sent::Turn {
                updates.push(Update::TurnEnded(TurnEnd::default()));
            }
            return;
        }
        let result = message.get("result").unwrap_or(&Value::Null);
        match kind {
            Sent::Initialize => {
                replies.push(json!({"jsonrpc": "2.0", "method": "initialized"}).to_string());
                let line = self.open_thread();
                replies.push(line);
            }
            Sent::Models => {
                let models = models_listed(result);
                if !models.is_empty() {
                    updates.push(Update::Models(models));
                }
            }
            Sent::Thread => {
                let thread = result.get("thread").unwrap_or(&Value::Null);
                let id = str_at(thread, "id").to_string();
                if id.is_empty() {
                    return;
                }
                self.thread = Some(id.clone());
                updates.push(Update::Session {
                    id: id.clone(),
                    model: result
                        .get("model")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                });
                // A level picked here is what the next turn starts with.
                let effort = self
                    .effort
                    .clone()
                    .or_else(|| result.get("reasoningEffort").and_then(Value::as_str).map(str::to_owned));
                if let Some(effort) = effort {
                    updates.push(Update::Effort(effort));
                }
                if let Some(name) = thread.get("name").and_then(Value::as_str) {
                    updates.push(Update::Title(name.to_string()));
                }
                if self.resume.is_some() && self.wants_history {
                    let line = self.request(
                        "thread/turns/list",
                        json!({
                            "threadId": id,
                            "limit": HISTORY_TURNS,
                            "sortDirection": "desc",
                            "itemsView": "full",
                        }),
                        Sent::History,
                    );
                    replies.push(line);
                } else {
                    replies.extend(self.flush_queued());
                }
                let line = self.request("model/list", json!({}), Sent::Models);
                replies.push(line);
            }
            Sent::History => {
                let turns = result.get("data").and_then(Value::as_array);
                let more = result.get("nextCursor").is_some_and(|cursor| !cursor.is_null());
                if more {
                    updates.push(Update::Notice {
                        error: false,
                        text: "Earlier messages are not shown".into(),
                    });
                }
                // They come newest first.
                for turn in turns.into_iter().flatten().rev() {
                    self.history_turn = turn.get("id").and_then(Value::as_str).map(str::to_owned);
                    for item in turn.get("items").and_then(Value::as_array).into_iter().flatten() {
                        self.item(item, true, true, updates);
                    }
                    if turn.get("durationMs").is_some_and(|ms| !ms.is_null()) {
                        updates.push(Update::TurnEnded(turn_end(turn)));
                    }
                }
                self.history_turn = None;
                replies.extend(self.flush_queued());
            }
            Sent::Turn => {
                if let Some(turn) = result.pointer("/turn/id").and_then(Value::as_str) {
                    self.turn = Some(turn.to_string());
                    updates.push(Update::UserId(turn.to_string()));
                }
            }
            Sent::Revert => {
                self.turn = None;
                updates.push(Update::Rewound(Ok(())));
            }
            Sent::Other => {}
        }
    }

    fn flush_queued(&mut self) -> Vec<String> {
        let queued = std::mem::take(&mut self.queued);
        queued.iter().flat_map(|text| self.send(text)).collect()
    }

    fn notification(&mut self, method: &str, params: &Value, updates: &mut Vec<Update>) {
        let item_id = || str_at(params, "itemId").to_string();
        let delta = || str_at(params, "delta").to_string();
        match method {
            // The server ran a turn on another model than the one asked for.
            "model/rerouted" => {
                if let Some(model) = params.get("toModel").and_then(Value::as_str) {
                    updates.push(Update::Model(model.to_string()));
                }
            }
            "turn/started" => {
                self.turn = params
                    .pointer("/turn/id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                updates.push(Update::TurnStarted);
                if let Some(turn) = &self.turn {
                    updates.push(Update::UserId(turn.clone()));
                }
            }
            "turn/completed" => {
                self.turn = None;
                updates.push(Update::TurnEnded(turn_end(
                    params.get("turn").unwrap_or(&Value::Null),
                )));
            }
            "item/started" => {
                if let Some(item) = params.get("item") {
                    self.item(item, false, false, updates);
                }
            }
            "item/completed" => {
                if let Some(item) = params.get("item") {
                    self.item(item, true, false, updates);
                }
            }
            "item/agentMessage/delta" => updates.push(Update::TextDelta {
                id: item_id(),
                text: delta(),
            }),
            "item/reasoning/summaryTextDelta" => updates.push(Update::ThinkingDelta {
                id: item_id(),
                text: delta(),
            }),
            "item/reasoning/summaryPartAdded" => updates.push(Update::ThinkingDelta {
                id: item_id(),
                text: "\n\n".into(),
            }),
            "item/commandExecution/outputDelta" => updates.push(Update::ToolOutput {
                id: item_id(),
                text: delta(),
            }),
            "item/fileChange/patchUpdated" => {
                let id = item_id();
                for (index, change) in changes(params).enumerate() {
                    updates.push(Update::Tool(file_change(&id, index, change, &self.cwd)));
                }
            }
            "turn/plan/updated" => {
                let todos = params
                    .get("plan")
                    .and_then(Value::as_array)
                    .map(|steps| {
                        steps
                            .iter()
                            .map(|step| Todo {
                                text: str_at(step, "step").to_string(),
                                state: TodoState::parse(str_at(step, "status")),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                updates.push(Update::Todos {
                    id: format!("plan:{}", str_at(params, "turnId")),
                    todos,
                });
            }
            "thread/tokenUsage/updated" => {
                let usage = params.get("tokenUsage").unwrap_or(&Value::Null);
                // What the last turn was sent and wrote, all of which the
                // next one is sent again.
                let tokens = usage
                    .pointer("/last/totalTokens")
                    .or_else(|| usage.pointer("/last/inputTokens"))
                    .and_then(Value::as_u64);
                if let Some(tokens) = tokens {
                    updates.push(Update::Usage {
                        tokens,
                        window: usage.get("modelContextWindow").and_then(Value::as_u64),
                    });
                }
            }
            "thread/name/updated" => {
                if let Some(name) = params
                    .get("name")
                    .or_else(|| params.get("threadName"))
                    .and_then(Value::as_str)
                {
                    updates.push(Update::Title(name.to_string()));
                }
            }
            "error" => {
                let retrying = params
                    .get("willRetry")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !retrying {
                    updates.push(Update::Notice {
                        error: true,
                        text: str_at(params.get("error").unwrap_or(&Value::Null), "message")
                            .to_string(),
                    });
                }
            }
            "serverRequest/resolved" => {
                let request = match params.get("requestId") {
                    Some(Value::String(id)) => id.clone(),
                    Some(other) => other.to_string(),
                    None => return,
                };
                if self.waiting.remove(&request).is_some() {
                    updates.push(Update::Answered {
                        request,
                        label: "Answered elsewhere".into(),
                    });
                }
            }
            _ => {}
        }
    }

    /// Reads a thread item. `done` says whether it has completed; `past`,
    /// whether it is from the history of a resumed thread.
    fn item(&mut self, item: &Value, done: bool, past: bool, updates: &mut Vec<Update>) {
        let id = str_at(item, "id").to_string();
        match str_at(item, "type") {
            // What the person typed live is already shown.
            "userMessage" if past => {
                let text: Vec<&str> = item
                    .get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|part| str_at(part, "type") == "text")
                    .map(|part| str_at(part, "text"))
                    .collect();
                let text = text.join("\n");
                if !text.trim().is_empty() {
                    updates.push(Update::User(text));
                    if let Some(turn) = &self.history_turn {
                        updates.push(Update::UserId(turn.clone()));
                    }
                }
            }
            "agentMessage" if done => updates.push(Update::Text {
                id,
                text: str_at(item, "text").to_string(),
            }),
            "reasoning" => {
                let summary: Vec<&str> = item
                    .get("summary")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                if done {
                    updates.push(Update::Thinking {
                        id,
                        text: summary.join("\n\n"),
                    });
                } else {
                    updates.push(Update::ThinkingDelta {
                        id,
                        text: String::new(),
                    });
                }
            }
            "commandExecution" => {
                let tool = command(item, &self.cwd);
                updates.push(Update::Tool(tool));
                if done {
                    let ok = str_at(item, "status") == "completed"
                        && item.get("exitCode").and_then(Value::as_i64).unwrap_or(0) == 0;
                    let exit = item.get("exitCode").and_then(Value::as_i64);
                    updates.push(Update::ToolDone {
                        id,
                        ok,
                        output: item
                            .get("aggregatedOutput")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        diff: None,
                        detail: exit.filter(|code| *code != 0).map(|code| format!("exit {code}")),
                    });
                }
            }
            "fileChange" => {
                let status = str_at(item, "status");
                for (index, change) in changes(item).enumerate() {
                    let mut tool = file_change(&id, index, change, &self.cwd);
                    if done {
                        tool = tool.finished(status == "completed");
                    }
                    updates.push(Update::Tool(tool));
                }
            }
            "dynamicToolCall" if str_at(item, "tool") == tools::OPEN_FILE && is_null(item, "namespace") => {
                let arguments = item.get("arguments").unwrap_or(&Value::Null);
                let mut tool = tools::open_row(&id, tools::OPEN_FILE, arguments, &self.cwd);
                if done {
                    tool = tool.finished(item.get("success") != Some(&Value::Bool(false)));
                    if tool.status == ToolStatus::Failed {
                        tool.output = mcp_output(item);
                    }
                }
                updates.push(Update::Tool(tool));
            }
            "mcpToolCall" | "dynamicToolCall" => {
                let server = str_at(item, "server");
                let name = str_at(item, "tool");
                let subject = if server.is_empty() {
                    name.to_string()
                } else {
                    format!("{server}: {name}")
                };
                let mut tool = Tool::new(&id, ToolKind::Mcp, name).with_subject(subject);
                if done {
                    let failed = item.get("error").is_some_and(|error| !error.is_null())
                        || item.get("success") == Some(&Value::Bool(false));
                    tool = tool.finished(!failed);
                    tool.output = mcp_output(item);
                }
                updates.push(Update::Tool(tool));
            }
            "webSearch" => {
                let mut tool =
                    Tool::new(&id, ToolKind::WebSearch, "web_search").with_subject(str_at(item, "query"));
                if done {
                    tool = tool.finished(true);
                }
                updates.push(Update::Tool(tool));
            }
            "collabAgentToolCall" => {
                let mut tool = Tool::new(&id, ToolKind::Task, "agent")
                    .with_subject(str_at(item, "prompt").lines().next().unwrap_or_default());
                if done {
                    tool = tool.finished(str_at(item, "status") != "failed");
                }
                updates.push(Update::Tool(tool));
            }
            "plan" if done => {
                let mut tool = Tool::new(&id, ToolKind::Plan, "plan").finished(true);
                tool.output = str_at(item, "text").to_string();
                updates.push(Update::Tool(tool));
            }
            "contextCompaction" if done => updates.push(Update::Notice {
                error: false,
                text: "The conversation was compacted".into(),
            }),
            "imageView" => {
                let tool = Tool::new(&id, ToolKind::Read, "image")
                    .on_file(str_at(item, "path"), &self.cwd)
                    .finished(true);
                updates.push(Update::Tool(tool));
            }
            _ => {}
        }
    }

    fn server_request(
        &mut self,
        method: &str,
        id: &Value,
        message: &Value,
        updates: &mut Vec<Update>,
        replies: &mut Vec<String>,
    ) {
        let params = message.get("params").unwrap_or(&Value::Null);
        let key = match id {
            Value::String(id) => id.clone(),
            other => other.to_string(),
        };
        let (title, detail, legacy) = match method {
            "item/tool/call" => {
                let result = self.tool_call(params, updates);
                replies.push(json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string());
                return;
            }
            "item/commandExecution/requestApproval" => {
                let command = params
                    .get("command")
                    .and_then(Value::as_str)
                    .map(unwrap_shell)
                    .unwrap_or_default();
                let reason = str_at(params, "reason");
                let detail = if command.is_empty() { reason.to_string() } else { command };
                ("Run this command?".to_string(), detail, false)
            }
            "item/fileChange/requestApproval" => {
                let reason = str_at(params, "reason");
                let detail = if reason.is_empty() {
                    "Codex wants to change files".to_string()
                } else {
                    reason.to_string()
                };
                ("Apply these changes?".to_string(), detail, false)
            }
            "execCommandApproval" => {
                let command = params
                    .get("command")
                    .and_then(Value::as_array)
                    .map(|words| {
                        words
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                ("Run this command?".to_string(), unwrap_shell(&command), true)
            }
            "applyPatchApproval" => (
                "Apply these changes?".to_string(),
                str_at(params, "reason").to_string(),
                true,
            ),
            _ => {
                replies.push(
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32601, "message": "Nexus can't answer this request"},
                    })
                    .to_string(),
                );
                return;
            }
        };
        self.waiting.insert(
            key.clone(),
            Waiting {
                id: id.clone(),
                legacy,
            },
        );
        updates.push(Update::Ask(Ask {
            request: key,
            title,
            detail,
            choices: vec![
                Choice {
                    label: "Allow".into(),
                    answer: Answer::Allow,
                },
                Choice {
                    label: "Allow for this chat".into(),
                    answer: Answer::AlwaysAllow,
                },
                Choice {
                    label: "Deny".into(),
                    answer: Answer::Deny,
                },
            ],
            questions: Vec::new(),
            answered: None,
        }));
    }

    /// Runs one of Nexus's own tools for the thread, and says how it went.
    fn tool_call(&mut self, params: &Value, updates: &mut Vec<Update>) -> Value {
        let name = str_at(params, "tool");
        let outcome = if self.tools && name == tools::OPEN_FILE && is_null(params, "namespace") {
            let arguments = params.get("arguments").unwrap_or(&Value::Null);
            tools::opening(arguments, &self.cwd).map(|opening| {
                let text = tools::opened(&opening, &self.cwd);
                updates.push(Update::OpenFile(opening));
                text
            })
        } else {
            Err(format!("Nexus has no tool named {name}."))
        };
        let (text, success) = match outcome {
            Ok(text) => (text, true),
            Err(why) => (why, false),
        };
        json!({"contentItems": [{"type": "inputText", "text": text}], "success": success})
    }
}

/// Whether `value` has no `key`, or holds null there.
fn is_null(value: &Value, key: &str) -> bool {
    value.get(key).is_none_or(Value::is_null)
}

/// The models a `model/list` answer lists, leaving out those the server
/// keeps out of its own picker.
fn models_listed(result: &Value) -> Vec<Model> {
    result
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|model| model.get("hidden") != Some(&Value::Bool(true)))
        .filter_map(|model| {
            let id = model.get("model").or_else(|| model.get("id")).and_then(Value::as_str)?;
            let name = model
                .get("displayName")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or(id);
            let efforts = model
                .get("supportedReasoningEfforts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|option| option.get("reasoningEffort").and_then(Value::as_str))
                .map(str::to_owned)
                .collect();
            Some(Model {
                id: id.to_string(),
                resolved: id.to_string(),
                name: name.to_string(),
                description: str_at(model, "description").to_string(),
                more: false,
                efforts,
                default_effort: model
                    .get("defaultReasoningEffort")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            })
        })
        .collect()
}

/// The id the model list is asked for under by [`models_request`].
const MODELS_REQUEST: u64 = 2;

/// What to send the app server to hear only which models it offers: the
/// handshake, then the list. No thread is opened.
pub fn models_request() -> Vec<String> {
    let version = env!("CARGO_PKG_VERSION");
    vec![
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "clientInfo": {"name": "nexus", "title": "Nexus", "version": version},
                "capabilities": null,
            },
        })
        .to_string(),
        json!({"jsonrpc": "2.0", "method": "initialized"}).to_string(),
        json!({"jsonrpc": "2.0", "id": MODELS_REQUEST, "method": "model/list", "params": {}})
            .to_string(),
    ]
}

/// The models in the answer to [`models_request`], if `line` is that
/// answer: none when the server could not list them.
pub fn models_answer(line: &str) -> Option<Vec<Model>> {
    let message: Value = serde_json::from_str(line).ok()?;
    let answer = message.get("method").is_none()
        && message.get("id").and_then(Value::as_u64) == Some(MODELS_REQUEST);
    answer.then(|| message.get("result").map(models_listed).unwrap_or_default())
}

fn str_at<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn changes(value: &Value) -> impl Iterator<Item = &Value> {
    value
        .get("changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// One file of a change to files, as a row of its own.
fn file_change(item: &str, index: usize, change: &Value, cwd: &Path) -> Tool {
    let kind = change.pointer("/kind/type").and_then(Value::as_str).unwrap_or("update");
    let text = str_at(change, "diff");
    let (tool_kind, diff) = match kind {
        "add" => (ToolKind::Create, FileDiff::created(text)),
        "delete" => (ToolKind::Delete, FileDiff::deleted(text)),
        _ => (ToolKind::Edit, FileDiff::unified(text)),
    };
    let moved_to = change
        .pointer("/kind/move_path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut tool = Tool::new(format!("{item}:{index}"), tool_kind, "apply_patch")
        .on_file(str_at(change, "path"), cwd);
    if !moved_to.is_empty() {
        tool.detail = format!("→ {}", super::transcript::shown_path(&cwd.join(moved_to), cwd));
    }
    if tool_kind == ToolKind::Create {
        // A file Codex adds held nothing before.
        tool.original = Some("".into());
    }
    tool.diff = Some(diff);
    tool
}

/// The command Codex runs, without the `/bin/zsh -lc "…"` it is wrapped in.
fn unwrap_shell(command: &str) -> String {
    for shell in ["/bin/zsh -lc ", "/bin/bash -lc ", "bash -lc ", "zsh -lc ", "/bin/sh -c "] {
        if let Some(rest) = command.strip_prefix(shell) {
            let rest = rest.trim();
            for quote in ['"', '\''] {
                if let Some(inner) = rest
                    .strip_prefix(quote)
                    .and_then(|rest| rest.strip_suffix(quote))
                {
                    return if quote == '"' {
                        inner.replace("\\\"", "\"").replace("\\\\", "\\")
                    } else {
                        inner.to_string()
                    };
                }
            }
            return rest.to_string();
        }
    }
    command.to_string()
}

/// A command, shown as what it does when Codex could tell: reading a
/// file, listing a folder or searching.
fn command(item: &Value, cwd: &Path) -> Tool {
    let id = str_at(item, "id");
    let actions: Vec<&Value> = item
        .get("commandActions")
        .and_then(Value::as_array)
        .map(|actions| actions.iter().collect())
        .unwrap_or_default();
    let shown = match actions.as_slice() {
        [action] => str_at(action, "command").to_string(),
        _ => unwrap_shell(str_at(item, "command")),
    };
    if let [action] = actions.as_slice() {
        match str_at(action, "type") {
            "read" => {
                let path = str_at(action, "path");
                return Tool::new(id, ToolKind::Read, "read").on_file(path, cwd);
            }
            "listFiles" => {
                let path = str_at(action, "path");
                let tool = Tool::new(id, ToolKind::List, "list");
                return if path.is_empty() {
                    tool.with_subject(".")
                } else {
                    tool.on_file(path, cwd)
                };
            }
            "search" => {
                return Tool::new(id, ToolKind::Search, "search")
                    .with_subject(str_at(action, "query"))
                    .with_detail(str_at(action, "path"));
            }
            _ => {}
        }
    }
    Tool::new(id, ToolKind::Command, "shell").with_subject(shown)
}

fn mcp_output(item: &Value) -> String {
    if let Some(error) = item.get("error").filter(|error| !error.is_null()) {
        return str_at(error, "message").to_string();
    }
    let content = item
        .pointer("/result/content")
        .or_else(|| item.get("contentItems"))
        .and_then(Value::as_array);
    content
        .into_iter()
        .flatten()
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

fn turn_end(turn: &Value) -> TurnEnd {
    let status = str_at(turn, "status");
    let error = turn
        .get("error")
        .filter(|error| !error.is_null())
        .map(|error| str_at(error, "message").to_string())
        .filter(|message| !message.is_empty() && status == "failed");
    TurnEnd {
        seconds: turn
            .get("durationMs")
            .and_then(Value::as_f64)
            .map(|ms| ms / 1000.),
        cost: None,
        stopped: status == "interrupted",
        error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::transcript::{Entry, ToolStatus, Transcript};

    fn sent(line: &str) -> Value {
        serde_json::from_str(line).unwrap()
    }

    #[test]
    fn the_context_counts_what_the_last_turn_sent_and_wrote() {
        let mut codex = Codex::new(PathBuf::from("/work"), None);
        let line = r#"{"method":"thread/tokenUsage/updated","params":{"tokenUsage":{"total":{"totalTokens":90000,"inputTokens":88000},"last":{"totalTokens":31000,"inputTokens":30000,"outputTokens":1000},"modelContextWindow":272000}}}"#;
        let (updates, _) = codex.read_line(line);
        assert!(matches!(
            updates.as_slice(),
            [Update::Usage { tokens: 31000, window: Some(272000) }]
        ));
    }

    /// A Codex whose thread `th` is open.
    fn with_thread() -> Codex {
        let mut codex = Codex::new(PathBuf::from("/work"), None);
        codex.thread = Some("th".into());
        codex
    }

    #[test]
    fn compact_and_review_are_asked_for_as_codex_asks_for_them() {
        let mut codex = with_thread();
        let compact = sent(&codex.send("/compact")[0]);
        assert_eq!(compact["method"], "thread/compact/start");
        assert_eq!(compact["params"], json!({"threadId": "th"}));
        let review = sent(&codex.send(" /review ")[0]);
        assert_eq!(review["method"], "review/start");
        assert_eq!(review["params"], json!({"threadId": "th", "target": {"type": "uncommittedChanges"}}));
        let custom = sent(&codex.send("/review just the parser")[0]);
        assert_eq!(custom["params"]["target"], json!({"type": "custom", "instructions": "just the parser"}));
        // Anything else is a message, as is `/compact` with words after it.
        assert_eq!(sent(&codex.send("/compact now")[0])["method"], "turn/start");
        assert_eq!(sent(&codex.send("/reviewer")[0])["method"], "turn/start");
        // A command that fails ends the turn it was shown starting.
        let id = compact["id"].as_u64().unwrap();
        let (updates, _) = codex.read_line(&json!({"id": id, "error": {"message": "busy"}}).to_string());
        assert!(updates.contains(&Update::TurnEnded(TurnEnd::default())));
        // Said while it works, it is said to the turn.
        codex.turn = Some("t1".into());
        assert_eq!(sent(&codex.send("/compact")[0])["method"], "turn/steer");
    }

    #[test]
    fn going_back_reverts_the_thread_to_before_a_turn() {
        let mut codex = with_thread();
        let sent = sent(&codex.rewind("turn2")[0]);
        assert_eq!(sent["method"], "thread/revert");
        assert_eq!(sent["params"], json!({"threadId": "th", "beforeTurnId": "turn2"}));
        let id = sent["id"].as_u64().unwrap();
        let (updates, _) = codex.read_line(&json!({"id": id, "result": {"thread": {"id": "th"}}}).to_string());
        assert_eq!(updates, [Update::Rewound(Ok(()))]);

        // A refusal comes back as one, not as a notice in the chat.
        let id = sent_id(&codex.rewind("turn1")[0]);
        let refusal = json!({"id": id, "error": {"code": -32600, "message": "no such turn"}});
        let (updates, _) = codex.read_line(&refusal.to_string());
        assert_eq!(updates, [Update::Rewound(Err("no such turn".into()))]);
    }

    fn sent_id(line: &str) -> u64 {
        sent(line)["id"].as_u64().unwrap()
    }

    #[test]
    fn each_message_is_named_by_the_turn_it_started() {
        let mut codex = with_thread();
        let mut transcript = Transcript::default();
        transcript.add_user("first", None);
        let id = sent_id(&codex.send("first")[0]);
        let started = json!({"id": id, "result": {"turn": {"id": "turn1"}}});
        for update in codex.read_line(&started.to_string()).0 {
            transcript.apply(update);
        }
        // Said while that turn works: it joins the turn, so going back to it
        // alone cannot be done.
        transcript.add_user("also", None);
        let (updates, _) = codex.read_line(r#"{"method":"turn/started","params":{"threadId":"th","turn":{"id":"turn1"}}}"#);
        for update in updates {
            transcript.apply(update);
        }
        assert_eq!(transcript.user_id(0), Some("turn1"));
        assert!(transcript.can_edit(0));
        assert!(!transcript.can_edit(1));
    }

    #[test]
    fn the_handshake_starts_a_thread_then_sends_what_waited() {
        let mut codex = Codex::new(PathBuf::from("/work"), None);
        let start = codex.start(None, None);
        assert_eq!(sent(&start[0])["method"], "initialize");
        // Typed before the thread is ready: held back.
        assert!(codex.send("hello").is_empty());

        let (_, replies) = codex.read_line(r#"{"id":1,"result":{"userAgent":"x"}}"#);
        assert_eq!(sent(&replies[0])["method"], "initialized");
        let thread = sent(&replies[1]);
        assert_eq!(thread["method"], "thread/start");
        assert_eq!(thread["params"]["cwd"], "/work");

        let (updates, replies) =
            codex.read_line(r#"{"id":2,"result":{"thread":{"id":"th1"},"model":"gpt-x"}}"#);
        assert_eq!(
            updates,
            [Update::Session {
                id: "th1".into(),
                model: Some("gpt-x".into())
            }]
        );
        let turn = sent(&replies[0]);
        assert_eq!(turn["method"], "turn/start");
        assert_eq!(turn["params"]["threadId"], "th1");
        assert_eq!(turn["params"]["input"][0]["text"], "hello");
        assert!(turn["params"].get("model").is_none());
    }

    #[test]
    fn the_models_on_offer_are_asked_for_once_the_thread_is_open() {
        let mut codex = Codex::new(PathBuf::from("/work"), None);
        codex.start(None, None);
        codex.read_line(r#"{"id":1,"result":{}}"#);
        let (_, replies) = codex.read_line(r#"{"id":2,"result":{"thread":{"id":"th"},"model":"gpt-a"}}"#);
        let list = sent(replies.last().unwrap());
        assert_eq!(list["method"], "model/list");
        let reply = json!({"id": list["id"], "result": {"data": [
            {"id": "gpt-a", "model": "gpt-a", "displayName": "GPT-A", "description": "Fast", "hidden": false, "isDefault": true},
            {"id": "gpt-h", "model": "gpt-h", "displayName": "GPT-H", "description": "", "hidden": true, "isDefault": false},
        ], "nextCursor": null}});
        let (updates, _) = codex.read_line(&reply.to_string());
        assert_eq!(
            updates,
            [Update::Models(vec![Model {
                id: "gpt-a".into(),
                resolved: "gpt-a".into(),
                name: "GPT-A".into(),
                description: "Fast".into(),
                more: false,
                ..Default::default()
            }])]
        );
        // An older Codex without the list says nothing about it.
        let mut codex = with_thread();
        let id = codex.request("model/list", json!({}), Sent::Models);
        let refusal = json!({"id": sent(&id)["id"], "error": {"code": -32601, "message": "unknown method"}});
        assert!(codex.read_line(&refusal.to_string()).0.is_empty());
    }

    #[test]
    fn a_picked_model_opens_the_thread_and_starts_each_turn() {
        let mut codex = Codex::new(PathBuf::from("/work"), Some("th".into()));
        codex.start(Some("gpt-b"), None);
        let (_, replies) = codex.read_line(r#"{"id":1,"result":{}}"#);
        let resume = sent(&replies[1]);
        assert_eq!(resume["method"], "thread/resume");
        assert_eq!(resume["params"]["model"], "gpt-b");

        let mut codex = with_thread();
        codex.set_model("gpt-c");
        let turn = sent(&codex.send("hi")[0]);
        assert_eq!(turn["params"]["model"], "gpt-c");
        // A model the server switched to instead is shown as the one running.
        let (updates, _) = codex.read_line(
            r#"{"method":"model/rerouted","params":{"threadId":"th","turnId":"t","fromModel":"gpt-c","toModel":"gpt-d","reason":"x"}}"#,
        );
        assert_eq!(updates, [Update::Model("gpt-d".into())]);
    }

    #[test]
    fn how_hard_it_thinks_is_heard_from_the_thread_and_sent_with_each_turn() {
        // Nothing picked: the level the thread opened with.
        let mut codex = Codex::new(PathBuf::from("/work"), None);
        codex.start(None, None);
        codex.read_line(r#"{"id":1,"result":{}}"#);
        let (updates, _) =
            codex.read_line(r#"{"id":2,"result":{"thread":{"id":"th"},"model":"gpt-a","reasoningEffort":"medium"}}"#);
        assert!(updates.contains(&Update::Effort("medium".into())));
        let turn = sent(&codex.send("hi")[0]);
        assert!(turn["params"].get("effort").is_none());

        // Picked before the thread opened: that level, from the first turn.
        let mut codex = Codex::new(PathBuf::from("/work"), None);
        codex.start(None, Some("high"));
        codex.read_line(r#"{"id":1,"result":{}}"#);
        let (updates, _) =
            codex.read_line(r#"{"id":2,"result":{"thread":{"id":"th"},"model":"gpt-a","reasoningEffort":"medium"}}"#);
        assert!(updates.contains(&Update::Effort("high".into())));
        assert!(!updates.contains(&Update::Effort("medium".into())));
        let turn = sent(&codex.send("hi")[0]);
        assert_eq!(turn["params"]["effort"], "high");

        // Picked later: from the next turn on, and none goes back to the default.
        let mut codex = with_thread();
        codex.set_effort(Some("low"));
        assert_eq!(sent(&codex.send("hi")[0])["params"]["effort"], "low");
        let mut codex = with_thread();
        codex.set_effort(None);
        assert!(sent(&codex.send("hi")[0])["params"].get("effort").is_none());
    }

    #[test]
    fn each_model_lists_the_levels_it_thinks_at() {
        let listed = models_listed(&json!({"data": [
            {"model": "gpt-a", "displayName": "GPT-A", "description": "", "defaultReasoningEffort": "medium",
             "supportedReasoningEfforts": [
                {"reasoningEffort": "low", "description": "Fast"},
                {"reasoningEffort": "medium", "description": "Balanced"},
                {"reasoningEffort": "xhigh", "description": "Deep"},
             ]},
            {"model": "gpt-b", "displayName": "GPT-B", "description": ""},
        ]}));
        assert_eq!(listed[0].efforts, ["low", "medium", "xhigh"]);
        assert_eq!(listed[0].default_effort.as_deref(), Some("medium"));
        assert!(listed[1].efforts.is_empty());
        assert_eq!(listed[1].default_effort, None);
    }

    #[test]
    fn a_thread_still_held_elsewhere_is_asked_for_again() {
        let mut codex = Codex::new(PathBuf::from("/work"), Some("th".into()));
        codex.start(None, None);
        let (_, replies) = codex.read_line(r#"{"id":1,"result":{}}"#);
        assert_eq!(sent(&replies[1])["method"], "thread/resume");
        let held = |id: u64| {
            format!(r#"{{"id":{id},"error":{{"code":-1,"message":"thread th already has an active writer"}}}}"#)
        };
        let (updates, _) = codex.read_line(&held(2));
        assert_eq!(updates, [Update::RetryLater]);
        // Asked again, until it has been asked often enough.
        let mut id = 2;
        for _ in 1..OPEN_ATTEMPTS {
            let again = codex.retry();
            assert_eq!(sent(&again[0])["method"], "thread/resume");
            id += 1;
            let (updates, _) = codex.read_line(&held(id));
            if codex.open_attempts < OPEN_ATTEMPTS {
                assert_eq!(updates, [Update::RetryLater]);
            } else {
                assert!(matches!(&updates[0], Update::Notice { error: true, .. }));
            }
        }
        // Once open, there is nothing to ask again.
        let again = codex.retry();
        assert_eq!(sent(&again[0])["method"], "thread/resume");
        codex.read_line(&format!(r#"{{"id":{},"result":{{"thread":{{"id":"th"}}}}}}"#, id + 1));
        assert_eq!(codex.thread.as_deref(), Some("th"));
        assert!(codex.retry().is_empty());
    }

    #[test]
    fn a_turn_streams_into_the_transcript() {
        let mut codex = Codex::new(PathBuf::from("/work"), None);
        codex.thread = Some("th".into());
        let lines = [
            r#"{"method":"turn/started","params":{"threadId":"th","turn":{"id":"turn1"}}}"#,
            r#"{"method":"item/started","params":{"item":{"type":"userMessage","id":"u","content":[{"type":"text","text":"hi"}]}}}"#,
            r#"{"method":"item/started","params":{"item":{"type":"agentMessage","id":"m1","text":""}}}"#,
            r#"{"method":"item/agentMessage/delta","params":{"itemId":"m1","delta":"Look"}}"#,
            r#"{"method":"item/agentMessage/delta","params":{"itemId":"m1","delta":"ing."}}"#,
            r#"{"method":"item/completed","params":{"item":{"type":"agentMessage","id":"m1","text":"Looking."}}}"#,
            r#"{"method":"item/started","params":{"item":{"type":"commandExecution","id":"c1","command":"/bin/zsh -lc \"cat src/main.rs\"","commandActions":[{"type":"read","command":"cat src/main.rs","name":"main.rs","path":"src/main.rs"}],"status":"inProgress"}}}"#,
            r#"{"method":"item/completed","params":{"item":{"type":"commandExecution","id":"c1","command":"x","commandActions":[{"type":"read","command":"cat src/main.rs","name":"main.rs","path":"src/main.rs"}],"status":"completed","exitCode":0,"aggregatedOutput":"fn main"}}}"#,
            r#"{"method":"item/started","params":{"item":{"type":"commandExecution","id":"c2","command":"/bin/zsh -lc \"cargo test\"","commandActions":[{"type":"unknown","command":"cargo test"}],"status":"inProgress"}}}"#,
            r#"{"method":"item/commandExecution/outputDelta","params":{"itemId":"c2","delta":"running 3 tests\n"}}"#,
            r#"{"method":"item/completed","params":{"item":{"type":"commandExecution","id":"c2","command":"x","commandActions":[{"type":"unknown","command":"cargo test"}],"status":"failed","exitCode":101,"aggregatedOutput":"running 3 tests\nfailed"}}}"#,
            r#"{"method":"item/completed","params":{"item":{"type":"fileChange","id":"f1","status":"completed","changes":[{"path":"/work/a.txt","kind":{"type":"update","move_path":null},"diff":"@@ -1 +1 @@\n-hi\n+hello\n"},{"path":"/work/new.txt","kind":{"type":"add"},"diff":"x\ny\n"}]}}}"#,
            r#"{"method":"turn/completed","params":{"threadId":"th","turn":{"id":"turn1","status":"completed","durationMs":8335,"error":null}}}"#,
        ];
        let mut transcript = Transcript::default();
        transcript.add_user("hi", None);
        for line in lines {
            for update in codex.read_line(line).0 {
                transcript.apply(update);
            }
        }
        let rows: Vec<String> = transcript
            .entries
            .iter()
            .map(|entry| match entry {
                Entry::User(text) => format!("user {text}"),
                Entry::Text(text) => format!("text {}", text.text),
                Entry::Tool(tool) => format!(
                    "{:?} {:?} {} {}",
                    tool.kind, tool.status, tool.subject, tool.detail
                ),
                Entry::TurnEnd(end) => format!("end {:?}", end.seconds),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(
            rows,
            [
                "user hi",
                "text Looking.",
                "Read Done src/main.rs ",
                "Command Failed cargo test exit 101",
                "Edit Done a.txt ",
                "Create Done new.txt ",
                "end Some(8.335)",
            ]
        );
        let Entry::Tool(failed) = &transcript.entries[3] else {
            panic!()
        };
        assert_eq!(failed.output, "running 3 tests\nfailed");
        assert_eq!(failed.status, ToolStatus::Failed);
        assert!(!transcript.working);
        // A changed file is compared by taking the change back out; an
        // added one held nothing before.
        let changed = transcript.edits_to(Path::new("/work/a.txt"));
        assert_eq!(changed.original, None);
        assert_eq!(crate::agent::review::before("hello\n", &changed).as_deref(), Some("hi\n"));
        let added = transcript.edits_to(Path::new("/work/new.txt"));
        assert_eq!(added.original.as_deref(), Some(""));
    }

    #[test]
    fn approvals_are_asked_and_answered() {
        let mut codex = Codex::new(PathBuf::from("/work"), None);
        let (updates, replies) = codex.read_line(
            r#"{"id":"srv-7","method":"item/commandExecution/requestApproval","params":{"threadId":"t","turnId":"u","itemId":"c","command":"/bin/zsh -lc \"rm -rf build\""}}"#,
        );
        assert!(replies.is_empty());
        let [Update::Ask(ask)] = updates.as_slice() else {
            panic!("no question")
        };
        assert_eq!(ask.detail, "rm -rf build");
        let answer = sent(&codex.answer(&ask.request, Answer::AlwaysAllow)[0]);
        assert_eq!(answer["id"], "srv-7");
        assert_eq!(answer["result"]["decision"], "acceptForSession");

        // Requests Nexus has no answer for are refused rather than left hanging.
        let (updates, replies) = codex.read_line(
            r#"{"id":9,"method":"item/tool/requestUserInput","params":{}}"#,
        );
        assert!(updates.is_empty());
        assert_eq!(sent(&replies[0])["id"], 9);
        assert!(sent(&replies[0])["error"].is_object());
    }

    #[test]
    fn a_resumed_thread_shows_its_history_in_order() {
        let mut codex = Codex::new(PathBuf::from("/work"), Some("th".into()));
        codex.start(None, None);
        let (_, replies) = codex.read_line(r#"{"id":1,"result":{}}"#);
        let resume = sent(&replies[1]);
        assert_eq!(resume["method"], "thread/resume");
        assert_eq!(resume["params"]["threadId"], "th");
        let (_, replies) = codex.read_line(r#"{"id":2,"result":{"thread":{"id":"th"}}}"#);
        assert_eq!(sent(&replies[0])["method"], "thread/turns/list");
        let (updates, _) = codex.read_line(
            r#"{"id":3,"result":{"data":[
                {"id":"t2","status":"completed","durationMs":1000,"items":[{"type":"userMessage","id":"u2","content":[{"type":"text","text":"second"}]}]},
                {"id":"t1","status":"completed","durationMs":2000,"items":[{"type":"userMessage","id":"u1","content":[{"type":"text","text":"first"}]},{"type":"agentMessage","id":"a1","text":"ok"}]}
            ],"nextCursor":null}}"#,
        );
        let users: Vec<&str> = updates
            .iter()
            .filter_map(|update| match update {
                Update::User(text) => Some(text.as_str()),
                Update::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["first", "ok", "second"]);
    }

    #[test]
    fn a_thread_carried_on_in_its_page_is_not_shown_twice() {
        // Started again after it stopped, with its turns already shown.
        let mut codex = Codex::new(PathBuf::from("/work"), Some("th".into()));
        codex.skip_history();
        codex.start(None, None);
        assert!(codex.send("carry on").is_empty());
        let (_, replies) = codex.read_line(r#"{"id":1,"result":{}}"#);
        assert_eq!(sent(&replies[1])["method"], "thread/resume");
        let (_, replies) = codex.read_line(r#"{"id":2,"result":{"thread":{"id":"th"}}}"#);
        let methods: Vec<String> = replies
            .iter()
            .map(|line| sent(line)["method"].as_str().unwrap_or_default().to_string())
            .collect();
        // What was typed meanwhile is sent at once; the past is not asked for.
        assert_eq!(methods, ["turn/start", "model/list"]);
    }

    #[test]
    fn shell_wrappers_are_taken_off() {
        assert_eq!(unwrap_shell(r#"/bin/zsh -lc "ls -la""#), "ls -la");
        assert_eq!(unwrap_shell(r#"/bin/zsh -lc 'echo "hi"'"#), r#"echo "hi""#);
        assert_eq!(unwrap_shell(r#"bash -lc "echo \"x\"""#), r#"echo "x""#);
        assert_eq!(unwrap_shell("cargo build"), "cargo build");
    }

    #[test]
    fn the_models_alone_are_asked_for_without_opening_a_thread() {
        let lines: Vec<Value> = models_request().iter().map(|line| sent(line)).collect();
        let methods: Vec<&str> = lines.iter().map(|line| line["method"].as_str().unwrap()).collect();
        assert_eq!(methods, ["initialize", "initialized", "model/list"]);
        let id = &lines[2]["id"];
        let listed = json!({"id": id, "result": {"data": [
            {"id": "gpt-a", "model": "gpt-a", "displayName": "GPT-A", "description": "Fast", "hidden": false},
            {"id": "gpt-h", "model": "gpt-h", "displayName": "GPT-H", "hidden": true},
        ]}});
        let models = models_answer(&listed.to_string()).unwrap();
        assert_eq!(models.iter().map(|model| model.name.as_str()).collect::<Vec<_>>(), ["GPT-A"]);
        // A refusal lists none; the handshake's answer and the server's own
        // requests are passed over.
        let refused = json!({"id": id, "error": {"code": -32601, "message": "unknown method"}});
        assert_eq!(models_answer(&refused.to_string()), Some(Vec::new()));
        assert_eq!(models_answer(&json!({"id": 1, "result": {}}).to_string()), None);
        let asking = json!({"id": id, "method": "item/commandExecution/requestApproval", "params": {}});
        assert_eq!(models_answer(&asking.to_string()), None);
    }

    #[test]
    fn a_new_thread_is_given_nexus_s_own_tools() {
        let mut codex = Codex::new(PathBuf::from("/work"), None);
        codex.offer_tools();
        let initialize = sent(&codex.start(None, None)[0]);
        assert_eq!(initialize["params"]["capabilities"]["experimentalApi"], true);
        let (_, replies) = codex.read_line(&json!({"id": 1, "result": {}}).to_string());
        let thread = sent(&replies[1]);
        assert_eq!(thread["method"], "thread/start");
        assert_eq!(thread["params"]["dynamicTools"][0]["name"], "open_file");
        assert_eq!(thread["params"]["dynamicTools"][0]["type"], "function");

        // A resumed thread kept them from when it started.
        let mut resumed = Codex::new(PathBuf::from("/work"), Some("th".into()));
        resumed.offer_tools();
        resumed.start(None, None);
        let (_, replies) = resumed.read_line(&json!({"id": 1, "result": {}}).to_string());
        let thread = sent(&replies[1]);
        assert_eq!(thread["method"], "thread/resume");
        assert!(thread["params"].get("dynamicTools").is_none());

        // A chat on another machine is given none, nor asks for them.
        let mut remote = Codex::new(PathBuf::from("/work"), None);
        assert!(sent(&remote.start(None, None)[0])["params"]["capabilities"].is_null());
        let (_, replies) = remote.read_line(&json!({"id": 1, "result": {}}).to_string());
        assert!(sent(&replies[1])["params"].get("dynamicTools").is_none());
    }

    #[test]
    fn open_file_calls_open_the_file_and_say_so() {
        let cwd = std::env::temp_dir().join(format!("nexus-codex-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cwd);
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(cwd.join("notes.txt"), "one\ntwo\n").unwrap();
        let mut codex = Codex::new(cwd.clone(), None);
        codex.offer_tools();
        codex.thread = Some("th".into());

        // As Codex 0.172.0 asks.
        let call = |id: u64, tool: &str, arguments: Value| {
            json!({"method": "item/tool/call", "id": id, "params": {"threadId": "th", "turnId": "t", "callId": "c", "namespace": null, "tool": tool, "arguments": arguments}}).to_string()
        };
        let (updates, replies) = codex.read_line(&call(0, "open_file", json!({"path": "notes.txt", "line": 2})));
        assert_eq!(
            updates,
            [Update::OpenFile(tools::Opening { path: cwd.join("notes.txt"), line: Some(2) })]
        );
        let reply = sent(&replies[0]);
        assert_eq!(reply["id"], 0);
        assert_eq!(reply["result"]["success"], true);
        assert_eq!(reply["result"]["contentItems"][0]["type"], "inputText");
        assert_eq!(reply["result"]["contentItems"][0]["text"], "Opened notes.txt at line 2 in Nexus.");

        let (updates, replies) = codex.read_line(&call(1, "open_file", json!({"path": "gone.txt"})));
        assert!(updates.is_empty());
        assert_eq!(sent(&replies[0])["result"]["success"], false);

        let (updates, replies) = codex.read_line(&call(2, "other", json!({})));
        assert!(updates.is_empty());
        assert_eq!(sent(&replies[0])["result"]["success"], false);

        // Its row names the file.
        let item = json!({"type": "dynamicToolCall", "id": "c", "namespace": null, "tool": "open_file", "arguments": {"path": "notes.txt", "line": 2}, "status": "completed", "contentItems": [{"type": "inputText", "text": "Opened notes.txt at line 2 in Nexus."}], "success": true});
        let (updates, _) = codex.read_line(&json!({"method": "item/completed", "params": {"item": item}}).to_string());
        let [Update::Tool(tool)] = updates.as_slice() else {
            panic!("expected a tool row, got {updates:?}");
        };
        assert_eq!(tool.kind, ToolKind::Open);
        assert_eq!(tool.subject, "notes.txt");
        assert_eq!(tool.detail, "line 2");
        assert_eq!(tool.status, ToolStatus::Done);
        assert!(tool.output.is_empty());
        let _ = std::fs::remove_dir_all(&cwd);
    }
}
