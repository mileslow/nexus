//! What Nexus lets the agents it runs do in Nexus itself, beside their own
//! tools: for now, open a file in the viewer beside the chat.
//!
//! Claude Code reaches it as an MCP server, `nexus`, that Nexus answers on
//! the agent's own input and output, so its tool is `mcp__nexus__open_file`.
//! Codex is given it as a tool of its thread when the thread starts.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::transcript::{shown_path, Tool, ToolKind};

/// What Claude Code calls the MCP server the tools come from.
pub const SERVER: &str = "nexus";

/// The tool that opens a file in the viewer.
pub const OPEN_FILE: &str = "open_file";

/// What Claude Code calls that tool.
pub const CLAUDE_OPEN_FILE: &str = "mcp__nexus__open_file";

const OPEN_FILE_DESCRIPTION: &str = "Open a file in Nexus, the app this chat runs in, so the \
user sees it in the file viewer beside the chat. Use it whenever the user asks you to open, show \
or bring up a file, or a place in one, rather than only printing its path. Give `line` to scroll \
to that line. A folder is shown in the file tree in the sidebar instead.";

/// What Claude Code adds to its instructions about the server.
pub const INSTRUCTIONS: &str = "This chat runs in Nexus, an app that shows the chat beside the \
files it works on. When the user asks to open or see a file, open it there with open_file.";

/// What `open_file` takes.
fn open_file_input() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {
                "type": "string",
                "description": "The file to open: an absolute path, or one relative to the working directory.",
            },
            "line": {
                "type": "integer",
                "minimum": 1,
                "description": "The line to scroll to, counting from 1.",
            },
        },
        "required": ["path"],
        "additionalProperties": false,
    })
}

/// The tools as an MCP server lists them.
pub fn mcp_tools() -> Value {
    json!([{
        "name": OPEN_FILE,
        "title": "Open in Nexus",
        "description": OPEN_FILE_DESCRIPTION,
        "inputSchema": open_file_input(),
        "annotations": {"readOnlyHint": true, "openWorldHint": false},
    }])
}

/// The tools as a Codex thread is given them.
pub fn codex_tools() -> Value {
    json!([{
        "type": "function",
        "name": OPEN_FILE,
        "description": OPEN_FILE_DESCRIPTION,
        "inputSchema": open_file_input(),
    }])
}

/// A file the agent asked to show.
#[derive(Clone, Debug, PartialEq)]
pub struct Opening {
    pub path: PathBuf,
    pub line: Option<u32>,
}

/// The line asked for, whether given as a number or, as some models write
/// it, as text.
fn line_of(arguments: &Value) -> Option<u32> {
    let line = arguments.get("line")?;
    let line = line
        .as_u64()
        .or_else(|| line.as_str().and_then(|text| text.trim().parse().ok()))?;
    u32::try_from(line).ok().filter(|line| *line > 0)
}

/// Where `path` leads from `cwd`, with a leading `~` taken as the home
/// folder.
fn resolve(path: &str, cwd: &Path) -> PathBuf {
    let home = || crate::links::home_dir();
    let path = match path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        Some(rest) => home().map_or_else(|| PathBuf::from(path), |home| home.join(rest)),
        None if path == "~" => home().unwrap_or_else(|| PathBuf::from(path)),
        None => PathBuf::from(path),
    };
    crate::links::normalize(&cwd.join(path))
}

/// What the agent asked `open_file` to open, from `cwd`; or, when there is
/// nothing there, what to tell it.
pub fn opening(arguments: &Value, cwd: &Path) -> Result<Opening, String> {
    let asked = arguments
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .ok_or("Give the path of the file to open.")?;
    let line = line_of(arguments);
    let path = resolve(asked, cwd);
    if path.exists() {
        return Ok(Opening { path, line });
    }
    // `src/main.rs:42`, the way paths are often written with a line.
    if let Some((file, number)) = asked.rsplit_once(':') {
        let path = resolve(file, cwd);
        if let (Ok(number), true) = (number.parse::<u32>(), path.is_file()) {
            return Ok(Opening {
                path,
                line: line.or((number > 0).then_some(number)),
            });
        }
    }
    Err(format!("There is no file at {}.", path.display()))
}

/// What to tell the agent once a file is open.
pub fn opened(opening: &Opening, cwd: &Path) -> String {
    let shown = shown_path(&opening.path, cwd);
    match opening.line {
        _ if opening.path.is_dir() => format!("Showed the folder {shown} in Nexus's file tree."),
        Some(line) => format!("Opened {shown} at line {line} in Nexus."),
        None => format!("Opened {shown} in Nexus."),
    }
}

/// The row a call to `open_file` makes in the chat.
pub fn open_row(id: &str, name: &str, arguments: &Value, cwd: &Path) -> Tool {
    let mut tool = Tool::new(id, ToolKind::Open, name);
    if let Some(path) = arguments.get("path").and_then(Value::as_str) {
        let path = resolve(path, cwd);
        tool.subject = shown_path(&path, cwd);
        tool.path = Some(path);
    }
    if let Some(line) = line_of(arguments) {
        tool.detail = format!("line {line}");
    }
    tool
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nexus-tools-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        dir
    }

    #[test]
    fn claude_names_the_tool_after_the_server() {
        assert_eq!(CLAUDE_OPEN_FILE, format!("mcp__{SERVER}__{OPEN_FILE}"));
    }

    #[test]
    fn paths_are_read_from_the_working_folder() {
        let cwd = folder("paths");
        let file = cwd.join("src/main.rs");
        let asked = |arguments: Value| opening(&arguments, &cwd);

        assert_eq!(asked(json!({"path": "src/main.rs"})), Ok(Opening { path: file.clone(), line: None }));
        assert_eq!(
            asked(json!({"path": "./src/../src/main.rs", "line": 3})),
            Ok(Opening { path: file.clone(), line: Some(3) })
        );
        assert_eq!(
            asked(json!({"path": file.to_string_lossy(), "line": "7"})),
            Ok(Opening { path: file.clone(), line: Some(7) })
        );
        // The line written onto the path.
        assert_eq!(
            asked(json!({"path": "src/main.rs:12"})),
            Ok(Opening { path: file.clone(), line: Some(12) })
        );
        // No line before the first.
        assert_eq!(
            asked(json!({"path": "src/main.rs", "line": 0})),
            Ok(Opening { path: file, line: None })
        );
        assert_eq!(
            asked(json!({"path": "src"})),
            Ok(Opening { path: cwd.join("src"), line: None })
        );

        let missing = asked(json!({"path": "src/gone.rs"})).unwrap_err();
        assert!(missing.starts_with("There is no file at "), "{missing}");
        assert!(asked(json!({"line": 2})).is_err());
        assert!(asked(json!({"path": "  "})).is_err());
        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn the_agent_is_told_what_was_opened() {
        let cwd = folder("told");
        let file = |line| Opening { path: cwd.join("src/main.rs"), line };
        assert_eq!(opened(&file(None), &cwd), "Opened src/main.rs in Nexus.");
        assert_eq!(opened(&file(Some(4)), &cwd), "Opened src/main.rs at line 4 in Nexus.");
        let dir = Opening { path: cwd.join("src"), line: None };
        assert_eq!(opened(&dir, &cwd), "Showed the folder src in Nexus's file tree.");
        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn a_call_shows_as_the_file_it_opened() {
        let cwd = Path::new("/work");
        let row = open_row("t1", CLAUDE_OPEN_FILE, &json!({"path": "src/a.rs", "line": 9}), cwd);
        assert_eq!(row.kind, ToolKind::Open);
        assert_eq!(Path::new(&row.subject), Path::new("src/a.rs"));
        assert_eq!(row.detail, "line 9");
        assert_eq!(row.path.as_deref(), Some(Path::new("/work/src/a.rs")));
    }
}
