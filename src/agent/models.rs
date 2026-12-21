//! The models a chat can run on, from both agents at once. A chat is not
//! a Claude Code chat or a Codex chat from the start: its picker offers
//! every model either agent has, and the model picked decides which agent
//! runs it.
//!
//! A running chat says which models its own agent offers. The other
//! agent's are asked for once a run, in the background, by starting it
//! just long enough to answer: no chat is opened and no model is used.
//!
//! A chat on another machine runs the agents installed there, signed in as
//! they are there, so each machine's models are kept apart.
//!
//! Claude Code updates itself while Nexus runs, and new models come with an
//! update. So the program each agent's models were heard from is noted, and
//! an agent on this machine whose program has changed since is asked again
//! when the list of models is opened.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use futures::channel::mpsc::TryRecvError;
use gpui::{App, BorrowAppContext as _, Global};

use super::process::{self, Output, Process};
use super::transcript::Model;
use super::{claude, codex, remote};
use crate::sessions::Agent;
use crate::ssh::SshTarget;

/// How long an agent has to list its models before it is given up on.
const ASK_TIMEOUT: Duration = Duration::from_secs(30);

/// Both agents, in the order the picker lists them.
pub const AGENTS: [Agent; 2] = [Agent::Claude, Agent::Codex];

/// What is known of the models one agent offers.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Offer {
    /// Not asked yet.
    #[default]
    Unknown,
    Asking,
    Known(Vec<Model>),
    /// It could not say: not installed, or not signed in.
    Unavailable,
}

/// Every model on offer, from both agents, for the whole app: on this
/// machine, and on each machine reached over SSH that a chat has run on.
#[derive(Default)]
pub struct Catalog {
    here: Offers,
    there: HashMap<SshTarget, Offers>,
}

impl Global for Catalog {}

impl Catalog {
    /// What is on offer on `machine`: this one, for none.
    pub fn on(&self, machine: Option<&SshTarget>) -> &Offers {
        static NOTHING: Offers = Offers {
            claude: Offer::Unknown,
            codex: Offer::Unknown,
            heard_from: [None, None],
            checking: [false, false],
        };
        match machine {
            None => &self.here,
            Some(machine) => self.there.get(machine).unwrap_or(&NOTHING),
        }
    }

    fn on_mut(&mut self, machine: Option<&SshTarget>) -> &mut Offers {
        match machine {
            None => &mut self.here,
            Some(machine) => self.there.entry(machine.clone()).or_default(),
        }
    }
}

/// The models both agents offer on one machine.
#[derive(Default)]
pub struct Offers {
    claude: Offer,
    codex: Offer,
    /// The program each agent's models were heard from, where known: on
    /// this machine only.
    heard_from: [Option<Program>; 2],
    /// Each agent whose program is being looked at for an update.
    checking: [bool; 2],
}

/// Where `agent` is kept in the lists of [`Offers`].
fn slot(agent: Agent) -> usize {
    match agent {
        Agent::Claude => 0,
        Agent::Codex => 1,
    }
}

/// One build of an agent's program: the file its command leads to, past
/// any links, with when it was written and its size. An update installs a
/// new file, or writes over the old one, and so reads as another program.
#[derive(Clone, Debug, PartialEq)]
struct Program {
    path: PathBuf,
    written: Option<SystemTime>,
    size: u64,
}

impl Program {
    /// The program `agent` runs as on this machine, now. Blocking.
    fn of(agent: Agent) -> Option<Program> {
        Program::at(&process::locate(agent.command())?.program)
    }

    /// The program the command at `path` is.
    fn at(path: &Path) -> Option<Program> {
        let path = std::fs::canonicalize(path).ok()?;
        let metadata = std::fs::metadata(&path).ok()?;
        Some(Program {
            written: metadata.modified().ok(),
            size: metadata.len(),
            path,
        })
    }
}

impl Offers {
    pub fn offer(&self, agent: Agent) -> &Offer {
        match agent {
            Agent::Claude => &self.claude,
            Agent::Codex => &self.codex,
        }
    }

    fn offer_mut(&mut self, agent: Agent) -> &mut Offer {
        match agent {
            Agent::Claude => &mut self.claude,
            Agent::Codex => &mut self.codex,
        }
    }

    /// The models `agent` offers, as far as is known.
    pub fn models(&self, agent: Agent) -> &[Model] {
        match self.offer(agent) {
            Offer::Known(models) => models,
            _ => &[],
        }
    }

    /// The model `name` stands for, as typed after `/model`: one named
    /// exactly that first, then one whose name starts with it, then one
    /// that holds it, newer models before older. Spaces, dashes and dots
    /// do not count, so `opus 4.8` finds `claude-opus-4-8`. An agent's own
    /// name stands for the first model it lists.
    pub fn find(&self, name: &str) -> Option<(Agent, &Model)> {
        let wanted = squash(name);
        if wanted.is_empty() {
            return None;
        }
        for agent in AGENTS {
            let names = match agent {
                Agent::Claude => ["claude", "claudecode"],
                Agent::Codex => ["codex", "openai"],
            };
            if names.contains(&wanted.as_str()) {
                if let Some(first) = self.models(agent).iter().find(|model| !model.more) {
                    return Some((agent, first));
                }
            }
        }
        let rank = |model: &Model| {
            let keys = [squash(&model.id), squash(&model.resolved), squash(&model.name)];
            if keys.iter().any(|key| *key == wanted) {
                Some(0)
            } else if keys.iter().any(|key| key.starts_with(&wanted)) {
                Some(1)
            } else if keys.iter().any(|key| key.contains(&wanted)) {
                Some(2)
            } else {
                None
            }
        };
        AGENTS
            .iter()
            .flat_map(|&agent| self.models(agent).iter().map(move |model| (agent, model)))
            .filter_map(|(agent, model)| rank(model).map(|rank| ((rank, model.more), agent, model)))
            .min_by_key(|(key, ..)| *key)
            .map(|(_, agent, model)| (agent, model))
    }
}

/// A name with only its letters and digits, in lower case.
fn squash(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// What follows `/model` in the message box, if that is what it holds:
/// empty for `/model` alone.
pub fn command(text: &str) -> Option<&str> {
    let rest = text.trim().strip_prefix("/model")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

/// Takes in the models `agent` offers on `machine`, as a running chat of
/// it there said.
pub fn offered(machine: Option<&SshTarget>, agent: Agent, models: Vec<Model>, cx: &mut App) {
    if models.is_empty() {
        return;
    }
    let catalog = cx.default_global::<Catalog>();
    *catalog.on_mut(machine).offer_mut(agent) = Offer::Known(models);
    if machine.is_none() {
        // The chat started it just now, from the program there is now.
        let program = cx.background_executor().spawn(async move { Program::of(agent) });
        cx.spawn(async move |cx| {
            let program = program.await;
            let _ = cx.update(|cx| {
                cx.update_global::<Catalog, _>(|catalog, _| {
                    catalog.on_mut(None).heard_from[slot(agent)] = program;
                })
            });
        })
        .detach();
    }
}

/// Asks each agent on `machine` whose models are not known, apart from
/// `except`, for them, from `cwd`. They are asked once a run; observe
/// [`Catalog`] to hear the answers.
pub fn ask(machine: Option<&SshTarget>, cwd: &Path, except: Option<Agent>, cx: &mut App) {
    for agent in AGENTS {
        if Some(agent) == except {
            continue;
        }
        let catalog = cx.default_global::<Catalog>();
        if *catalog.on(machine).offer(agent) != Offer::Unknown {
            continue;
        }
        *catalog.on_mut(machine).offer_mut(agent) = Offer::Asking;
        let cwd = cwd.to_path_buf();
        let machine = machine.cloned();
        let asked = machine.clone();
        let found = cx.background_executor().spawn(async move {
            // Noted before it is asked, so that an update in the meantime
            // is caught the next time.
            let program = asked.is_none().then(|| Program::of(agent)).flatten();
            (ask_agent(asked.as_ref(), agent, &cwd), program)
        });
        cx.spawn(async move |cx| {
            let (found, program) = found.await;
            let _ = cx.update(|cx| {
                cx.update_global::<Catalog, _>(|catalog, _| {
                    // A chat of it may have said in the meantime.
                    let offers = catalog.on_mut(machine.as_ref());
                    if !matches!(offers.offer(agent), Offer::Known(_)) {
                        *offers.offer_mut(agent) = match found {
                            Some(models) => {
                                offers.heard_from[slot(agent)] = program;
                                Offer::Known(models)
                            }
                            None => Offer::Unavailable,
                        };
                    }
                })
            });
        })
        .detach();
    }
}

/// Asks each agent on `machine` whose program has changed since its models
/// were heard for them again, from `cwd`: new models come with updates.
/// The models heard before stay listed until the answer. Only this machine
/// is looked at; a machine reached over SSH is heard from again as chats
/// start there.
pub fn refresh(machine: Option<&SshTarget>, cwd: &Path, cx: &mut App) {
    if machine.is_some() {
        return;
    }
    for agent in AGENTS {
        let offers = cx.default_global::<Catalog>().on_mut(None);
        if !matches!(offers.offer(agent), Offer::Known(_)) || offers.checking[slot(agent)] {
            continue;
        }
        offers.checking[slot(agent)] = true;
        let heard_from = offers.heard_from[slot(agent)].clone();
        let cwd = cwd.to_path_buf();
        let found = cx.background_executor().spawn(async move {
            let program = Program::of(agent)?;
            if Some(&program) == heard_from.as_ref() {
                return None;
            }
            Some((ask_agent(None, agent, &cwd)?, program))
        });
        cx.spawn(async move |cx| {
            let found = found.await;
            let _ = cx.update(|cx| {
                cx.update_global::<Catalog, _>(|catalog, _| {
                    let offers = catalog.on_mut(None);
                    offers.checking[slot(agent)] = false;
                    // An update that cannot say its models keeps the old
                    // ones, and is asked again the next time.
                    if let Some((models, program)) = found {
                        *offers.offer_mut(agent) = Offer::Known(models);
                        offers.heard_from[slot(agent)] = Some(program);
                    }
                })
            });
        })
        .detach();
    }
}

/// Forgets that the agents on `machine` could not say which models they
/// offer, so they are asked again: after signing in there, say.
pub fn ask_again(machine: Option<&SshTarget>, cx: &mut App) {
    let offers = cx.default_global::<Catalog>().on_mut(machine);
    for agent in AGENTS {
        if *offers.offer(agent) == Offer::Unavailable {
            *offers.offer_mut(agent) = Offer::Unknown;
        }
    }
}

/// Starts `agent` on `machine` just long enough to hear which models it
/// offers. Blocking.
fn ask_agent(machine: Option<&SshTarget>, agent: Agent, cwd: &Path) -> Option<Vec<Model>> {
    let (args, lines) = match agent {
        Agent::Claude => (claude::arguments(None, claude::Extras::default()), vec![claude::models_request()]),
        Agent::Codex => (codex::arguments(), codex::models_request()),
    };
    // Dropped on the way out, which stops it.
    let (process, mut receiver) = match machine {
        Some(machine) => {
            let start = remote::Start {
                program: agent.command(),
                args: &args,
                env: &[],
                dir: (!cwd.as_os_str().is_empty()).then_some(cwd),
                log_of: None,
                key: None,
            };
            let (process, receiver, _) = remote::start(machine, &start).ok()?;
            (process, receiver)
        }
        None => {
            let launch = process::locate(agent.command())?;
            let cwd = if cwd.is_dir() {
                cwd.to_path_buf()
            } else {
                crate::links::home_dir().unwrap_or_else(|| PathBuf::from("/"))
            };
            Process::spawn(&launch, &args, &cwd).ok()?
        }
    };
    for line in lines {
        process.send(line);
    }
    let deadline = Instant::now() + ASK_TIMEOUT;
    while Instant::now() < deadline {
        match receiver.try_recv() {
            Ok(Output::Line(line)) => {
                let answer = match agent {
                    Agent::Claude => claude::models_answer(&line),
                    Agent::Codex => codex::models_answer(&line),
                };
                if let Some(models) = answer {
                    return (!models.is_empty()).then_some(models);
                }
            }
            Ok(Output::Exited { .. }) | Err(TryRecvError::Closed) => return None,
            Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    None
}

/// Remembers `model` of `agent`, thinking at `effort`, as what new chats
/// start on.
pub fn remember(agent: Agent, model: &str, effort: Option<&str>, cx: &mut App) {
    if let Some(store) = cx.try_global::<crate::app_state::Store>() {
        if store.chat_model() == Some((agent, model)) && store.chat_effort() == effort {
            return;
        }
        cx.update_global::<crate::app_state::Store, _>(|store, _| {
            store.set_chat_model(agent, model, effort)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, resolved: &str, name: &str, more: bool) -> Model {
        Model {
            id: id.into(),
            resolved: resolved.into(),
            name: name.into(),
            description: String::new(),
            more,
            ..Default::default()
        }
    }

    fn catalog() -> Offers {
        Offers {
            heard_from: [None, None],
            checking: [false, false],
            claude: Offer::Known(vec![
                model("opus", "claude-opus-5-5", "Opus 5.5", false),
                model("sonnet", "claude-sonnet-5-5", "Sonnet 5.5", false),
                model("haiku", "claude-haiku-5-5", "Haiku 5.5", false),
                model("claude-sonnet-5", "claude-sonnet-5", "Sonnet 5", true),
                model("claude-opus-4-8", "claude-opus-4-8", "Opus 4.8", true),
            ]),
            codex: Offer::Known(vec![
                model("gpt-6.2-sol", "gpt-6.2-sol", "GPT-6.2-Sol", false),
                model("gpt-6.2-astra", "gpt-6.2-astra", "GPT-6.2-Astra", false),
                model("gpt-6-astra", "gpt-6-astra", "GPT-6-Astra", false),
            ]),
        }
    }

    fn found(catalog: &Offers, name: &str) -> Option<(Agent, String)> {
        catalog.find(name).map(|(agent, model)| (agent, model.id.clone()))
    }

    #[test]
    fn a_model_is_found_by_any_of_its_names_across_both_agents() {
        let catalog = catalog();
        assert_eq!(found(&catalog, "sonnet"), Some((Agent::Claude, "sonnet".into())));
        assert_eq!(found(&catalog, "Sonnet 5"), Some((Agent::Claude, "claude-sonnet-5".into())));
        assert_eq!(found(&catalog, "opus 4.8"), Some((Agent::Claude, "claude-opus-4-8".into())));
        assert_eq!(found(&catalog, "claude-haiku-5-5"), Some((Agent::Claude, "haiku".into())));
        assert_eq!(found(&catalog, "GPT-6.2-Astra"), Some((Agent::Codex, "gpt-6.2-astra".into())));
        // Part of a name: the first listed, so the newest.
        assert_eq!(found(&catalog, "astra"), Some((Agent::Codex, "gpt-6.2-astra".into())));
        // An agent's name: the first model it lists.
        assert_eq!(found(&catalog, "codex"), Some((Agent::Codex, "gpt-6.2-sol".into())));
        assert_eq!(found(&catalog, "Claude"), Some((Agent::Claude, "opus".into())));
        assert_eq!(found(&catalog, "nonsense"), None);
        assert_eq!(found(&catalog, " - "), None);
    }

    #[test]
    fn an_older_model_comes_after_a_newer_one_of_the_same_name() {
        let catalog = catalog();
        // Both start with "sonnet"; the newer one is not held back.
        assert_eq!(found(&catalog, "sonn"), Some((Agent::Claude, "sonnet".into())));
        assert_eq!(found(&catalog, "opus"), Some((Agent::Claude, "opus".into())));
    }

    #[test]
    fn only_slash_model_is_taken_as_the_command() {
        assert_eq!(command("/model"), Some(""));
        assert_eq!(command("  /model  \n"), Some(""));
        assert_eq!(command("/model sonnet"), Some("sonnet"));
        assert_eq!(command("/model  opus 4.8 "), Some("opus 4.8"));
        assert_eq!(command("/models"), None);
        assert_eq!(command("/mod"), None);
        assert_eq!(command("/compact"), None);
        assert_eq!(command("use /model to switch"), None);
    }

    #[test]
    fn nothing_is_known_until_it_is_said() {
        let catalog = Catalog::default();
        let here = catalog.on(None);
        assert_eq!(*here.offer(Agent::Codex), Offer::Unknown);
        assert!(here.models(Agent::Claude).is_empty());
        assert_eq!(found(here, "sonnet"), None);
    }

    #[test]
    fn each_machine_has_its_own_models() {
        let vm = SshTarget::host("build-box").unwrap();
        let mut catalog = Catalog::default();
        *catalog.on_mut(Some(&vm)) = self::catalog();
        // What one machine offers says nothing of another.
        assert_eq!(found(catalog.on(Some(&vm)), "sonnet"), Some((Agent::Claude, "sonnet".into())));
        assert_eq!(found(catalog.on(None), "sonnet"), None);
        let other = SshTarget::host("render-dev").unwrap();
        assert_eq!(*catalog.on(Some(&other)).offer(Agent::Claude), Offer::Unknown);
    }

    #[test]
    fn an_updated_program_reads_as_another() {
        let dir = std::env::temp_dir().join(format!("nexus-models-program-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("claude");
        std::fs::write(&program, "first build").unwrap();
        let first = Program::at(&program).unwrap();
        assert_eq!(Program::at(&program), Some(first.clone()), "the same until it changes");
        // Written over in place, as a package manager does.
        std::fs::write(&program, "the second build").unwrap();
        assert_ne!(Program::at(&program), Some(first));
        assert_eq!(Program::at(&dir.join("missing")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_moved_to_a_new_version_reads_as_another_program() {
        let dir = std::env::temp_dir().join(format!("nexus-models-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("versions")).unwrap();
        // Laid out as Claude Code installs itself: a link to the version in use.
        std::fs::write(dir.join("versions/2.1.353"), "a build").unwrap();
        std::fs::write(dir.join("versions/2.1.354"), "a build").unwrap();
        let command = dir.join("claude");
        std::os::unix::fs::symlink(dir.join("versions/2.1.353"), &command).unwrap();
        let before = Program::at(&command).unwrap();
        assert!(before.path.ends_with("versions/2.1.353"));
        std::fs::remove_file(&command).unwrap();
        std::os::unix::fs::symlink(dir.join("versions/2.1.354"), &command).unwrap();
        assert_ne!(Program::at(&command), Some(before));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
