//! A record of the searches made in the chat list, to learn from: what was
//! asked for, what came back, how long it took, and which chat was opened
//! in the end. One JSON object a line, in `search-log.jsonl` beside the
//! app's state file, so scripted runs keep theirs apart.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{json, Value};

use crate::chat_search::{self, Found};
use crate::sessions::{Agent, Session};

const FILE_NAME: &str = "search-log.jsonl";
/// Past this size the log is moved aside to `search-log.1.jsonl`,
/// replacing the one moved aside before.
const MAX_BYTES: u64 = 10 * 1024 * 1024;

/// A search by description, from when it was started.
pub struct Ask {
    pub query: String,
    /// Whether it searched the chats' full text rather than their cards.
    pub deep: bool,
    /// The folder the chats were limited to, when they were.
    pub folder: Option<String>,
    pub agent: Option<Agent>,
    pub bookmarks_only: bool,
    /// How many chats the agent read, and how many older ones were left out.
    pub reading: usize,
    pub left_out: usize,
    pub started: Instant,
}

/// How a search by description ended.
pub enum Outcome<'a> {
    Found(&'a Found),
    Failed(&'a str),
    Stopped,
}

impl Ask {
    pub fn finished(&self, outcome: Outcome, sessions: &[Session]) {
        let (result, error, matches, carded) = match outcome {
            Outcome::Found(found) => ("found", None, &found.matches[..], found.carded),
            Outcome::Failed(message) => ("failed", Some(message), &[][..], None),
            Outcome::Stopped => ("stopped", None, &[][..], None),
        };
        let matches: Vec<Value> = matches
            .iter()
            .map(|found| {
                let mut entry = chat(sessions.iter().find(|session| session.id == found.id), &found.id);
                entry["reason"] = found.reason.clone().into();
                entry
            })
            .collect();
        write(json!({
            "event": "ask",
            "query": self.query,
            "folder": self.folder,
            "agent_filter": self.agent.map(Agent::label),
            "bookmarks_only": self.bookmarks_only,
            "searched_by": chat_search::AGENT_NAME,
            "method": if self.deep { "full text" } else { "summaries" },
            "chats_read": self.reading,
            "chats_with_summaries": carded,
            "left_out": self.left_out,
            "seconds": (self.started.elapsed().as_secs_f64() * 10.).round() / 10.,
            "outcome": result,
            "error": error,
            "matches": matches,
        }));
    }
}

/// Notes a chat opened from the list while the search box held `query`.
/// `row` counts from 0; `found_rank` is where the agent placed the chat
/// among what it found, if it found it.
pub fn opened(query: &str, ask: bool, row: usize, listed: usize, found_rank: Option<usize>, session: &Session) {
    write(json!({
        "event": "open",
        "mode": if ask { "ask" } else { "words" },
        "query": query,
        "row": row + 1,
        "listed": listed,
        "found_rank": found_rank.map(|rank| rank + 1),
        "chat": chat(Some(session), &session.id),
    }));
}

fn chat(session: Option<&Session>, id: &str) -> Value {
    match session {
        Some(session) => json!({
            "id": session.id,
            "agent": session.agent.label(),
            "title": session.title,
            "folder": session.cwd,
        }),
        None => json!({ "id": id }),
    }
}

fn path() -> Option<PathBuf> {
    Some(crate::app_state::state_path()?.parent()?.join(FILE_NAME))
}

fn write(entry: Value) {
    if let Some(path) = path() {
        append(&path, entry);
    }
}

fn append(path: &Path, mut entry: Value) {
    entry["at"] = crate::sessions::now_secs().into();
    entry["version"] = env!("CARGO_PKG_VERSION").into();
    if fs::metadata(path).is_ok_and(|meta| meta.len() > MAX_BYTES) {
        let _ = fs::rename(path, path.with_extension("1.jsonl"));
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut line = entry.to_string();
    line.push('\n');
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_one_line_each_and_move_aside_when_large() {
        let dir = std::env::temp_dir().join(format!("nexus-search-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join(FILE_NAME);

        append(&path, json!({ "event": "open", "query": "two\nlines" }));
        append(&path, json!({ "event": "ask" }));
        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["query"], "two\nlines");
        assert!(lines[1]["at"].as_u64().is_some());

        fs::write(&path, vec![b' '; MAX_BYTES as usize + 1]).unwrap();
        append(&path, json!({ "event": "ask" }));
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 1);
        assert!(dir.join("search-log.1.jsonl").is_file());
        let _ = fs::remove_dir_all(&dir);
    }
}
