//! The commands the message box lists once `/` starts it: the agent's own,
//! as the agent lists them, with the few Nexus carries out itself.

use std::ops::Range;

use crate::sessions::Agent;

/// A command that a message starting `/name` runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Command {
    /// What follows the `/`.
    pub name: String,
    /// Other names it answers to.
    pub aliases: Vec<String>,
    /// What may follow it, as `[name]` when it may be left out, or as
    /// `<instruction>` when it is needed.
    pub hint: String,
    pub description: String,
}

impl Command {
    pub fn new(name: &str, hint: &str, description: &str) -> Self {
        Command {
            name: name.to_string(),
            aliases: Vec::new(),
            hint: hint.to_string(),
            description: description.to_string(),
        }
    }

    fn with_aliases(mut self, aliases: &[&str]) -> Self {
        self.aliases = aliases.iter().map(|alias| alias.to_string()).collect();
        self
    }

    /// Whether it does nothing until something is typed after it, so that
    /// picking it waits for that rather than running it.
    pub fn needs_argument(&self) -> bool {
        let hint = self.hint.trim();
        !hint.is_empty() && !hint.starts_with('[') && !hint.to_lowercase().contains("optional")
    }

    pub fn answers_to(&self, name: &str) -> bool {
        self.name == name || self.aliases.iter().any(|alias| alias == name)
    }
}

/// Codex tells a program that drives it nothing of its commands, and runs
/// none of those typed in a message. These are the ones of its own list
/// that it carries out when asked another way, in its own words.
pub fn codex() -> Vec<Command> {
    vec![
        Command::new("review", "[instructions]", "review my current changes and find issues"),
        Command::new("compact", "", "summarize conversation to prevent hitting the context limit"),
    ]
}

/// The commands Nexus carries out itself, rather than the agent. `machine`
/// names the one the chat runs on, when that is not this one.
fn own(agent: Agent, machine: Option<&str>) -> Vec<Command> {
    let mut commands = vec![
        Command::new("model", "[model]", "Choose the model, and how hard it thinks"),
        // Claude Code calls it `/clear`, and `/reset`; Codex has `/clear`.
        Command::new("new", "", "Start over in a new chat").with_aliases(match agent {
            Agent::Claude => &["clear", "reset"],
            Agent::Codex => &["clear"],
        }),
        Command::new(
            "login",
            "",
            match agent {
                Agent::Claude => "Sign in to Claude Code, in a terminal beside the chat",
                Agent::Codex => "Sign in to Codex, in a terminal beside the chat",
            },
        ),
    ];
    if let Some(machine) = machine {
        commands.push(Command::new(
            "cd",
            "[folder]",
            &format!("Move the chat to another folder on {machine}, before it begins"),
        ));
    }
    commands
}

/// The list the message box shows: the agent's commands in the agent's
/// order, with Nexus's own words where Nexus carries the command out, and
/// then Nexus's own commands the agent does not have.
pub fn offered(agents: &[Command], agent: Agent, machine: Option<&str>) -> Vec<Command> {
    let own = own(agent, machine);
    let mut used = vec![false; own.len()];
    let mut list: Vec<Command> = agents
        .iter()
        .map(|command| {
            let names = std::iter::once(&command.name).chain(&command.aliases);
            let mine = names
                .into_iter()
                .find_map(|name| own.iter().position(|mine| mine.answers_to(name)));
            match mine {
                Some(index) => {
                    used[index] = true;
                    Command {
                        hint: own[index].hint.clone(),
                        description: own[index].description.clone(),
                        ..command.clone()
                    }
                }
                None => command.clone(),
            }
        })
        .collect();
    list.extend(own.into_iter().zip(used).filter(|(_, used)| !used).map(|(mine, _)| mine));
    list
}

/// The command being typed, when the message starts with `/` and the
/// cursor is in its first word: that word's range, from the `/`.
pub fn typed(text: &str, cursor: usize) -> Option<Range<usize>> {
    if !text.starts_with('/') {
        return None;
    }
    let end = text.find(char::is_whitespace).unwrap_or(text.len());
    (cursor >= 1 && cursor <= end).then_some(0..end)
}

/// The commands that `query`, typed after the `/`, finds, best first:
/// those whose name starts with it, then those with another name that
/// does, then those with a part of their name that does (`review` finds
/// `code-review`), then those whose name holds it anywhere. Each group
/// keeps the list's order. Nothing typed finds them all.
pub fn matching(commands: &[Command], query: &str) -> Vec<usize> {
    let query = query.to_lowercase();
    let mut found: Vec<(usize, usize)> = commands
        .iter()
        .enumerate()
        .filter_map(|(index, command)| {
            let name = command.name.to_lowercase();
            let aliases: Vec<String> = command.aliases.iter().map(|alias| alias.to_lowercase()).collect();
            let rank = if name.starts_with(&query) {
                0
            } else if aliases.iter().any(|alias| alias.starts_with(&query)) {
                1
            } else if name.split([':', '-', '_']).skip(1).any(|part| part.starts_with(&query)) {
                2
            } else if name.contains(&query) || aliases.iter().any(|alias| alias.contains(&query)) {
                3
            } else {
                return None;
            };
            Some((rank, index))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, index)| index).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(commands: &[Command], found: &[usize]) -> Vec<String> {
        found.iter().map(|&index| commands[index].name.clone()).collect()
    }

    fn claude_like() -> Vec<Command> {
        vec![
            Command::new("compact", "<optional custom summarization instructions>", "Free up context"),
            Command::new("clear", "[name]", "Start a new session").with_aliases(&["reset", "new"]),
            Command::new("usage", "", "Show session cost").with_aliases(&["cost", "stats"]),
            Command::new("code-review", "[low|high]", "Review the diff").with_aliases(&["review"]),
            Command::new("context", "", "Show current context usage"),
            Command::new("model", "<model>", "Set the AI model for Claude Code"),
            Command::new("batch", "<instruction>", "Plan a large change"),
            Command::new("imessage:access", "", "Manage iMessage channel access"),
        ]
    }

    #[test]
    fn only_a_first_word_starting_with_a_slash_is_a_command() {
        assert_eq!(typed("/", 1), Some(0..1));
        assert_eq!(typed("/comp", 5), Some(0..5));
        assert_eq!(typed("/comp", 2), Some(0..5));
        // Past the command, its arguments are being typed.
        assert_eq!(typed("/compact keep the tests", 9), None);
        assert_eq!(typed("/compact keep the tests", 8), Some(0..8));
        assert_eq!(typed("/compact", 0), None);
        assert_eq!(typed(" /compact", 2), None);
        assert_eq!(typed("look at /etc/hosts", 12), None);
        assert_eq!(typed("", 0), None);
    }

    #[test]
    fn names_that_start_with_what_is_typed_come_first() {
        let commands = claude_like();
        assert_eq!(names(&commands, &matching(&commands, "co")), ["compact", "code-review", "context", "usage"]);
        // Another name finds it, then a part of a name, then any part.
        assert_eq!(names(&commands, &matching(&commands, "rev")), ["code-review"]);
        assert_eq!(names(&commands, &matching(&commands, "re")), ["clear", "code-review"]);
        assert_eq!(names(&commands, &matching(&commands, "access")), ["imessage:access"]);
        assert_eq!(names(&commands, &matching(&commands, "ONTEX")), ["context"]);
        assert!(matching(&commands, "zzz").is_empty());
        assert_eq!(matching(&commands, "").len(), commands.len());
    }

    #[test]
    fn nexus_words_its_own_commands_and_adds_the_ones_the_agent_lacks() {
        let list = offered(&claude_like(), Agent::Claude, None);
        let model = list.iter().find(|command| command.name == "model").unwrap();
        assert_eq!(model.hint, "[model]");
        assert!(!model.needs_argument());
        // Claude Code's `/clear` starts over, as Nexus's `/new` does, and
        // keeps its own name.
        let clear = list.iter().find(|command| command.name == "clear").unwrap();
        assert_eq!(clear.aliases, ["reset", "new"]);
        assert_eq!(clear.hint, "");
        assert!(!list.iter().any(|command| command.name == "new"));
        // Its own commands keep their order; Nexus's come after.
        assert_eq!(list.last().unwrap().name, "login");
        assert_eq!(list.len(), claude_like().len() + 1);
        assert!(!list.iter().any(|command| command.name == "cd"));
        let remote = offered(&claude_like(), Agent::Claude, Some("ansa-vm"));
        assert_eq!(remote.last().unwrap().name, "cd");
        // Codex's list has none of them.
        let codex = offered(&codex(), Agent::Codex, None);
        assert_eq!(
            codex.iter().map(|command| command.name.as_str()).collect::<Vec<_>>(),
            ["review", "compact", "model", "new", "login"]
        );
    }

    #[test]
    fn only_a_needed_argument_holds_a_command_back() {
        let commands = claude_like();
        let needs = |name: &str| commands.iter().find(|command| command.name == name).unwrap().needs_argument();
        assert!(needs("batch"));
        assert!(needs("model"));
        assert!(!needs("compact"));
        assert!(!needs("clear"));
        assert!(!needs("context"));
        assert!(!needs("code-review"));
        assert!(Command::new("config", "key=value", "").needs_argument());
    }
}
