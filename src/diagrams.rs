//! Diagrams written in Markdown, drawn as pictures: a ` ```mermaid ` block,
//! or a ` ```dot ` (Graphviz) one, in a Markdown file's preview or in a
//! reply in a chat.
//!
//! They are drawn by the same scripts as the diagram files the viewer
//! opens (see [`crate::rendered`]), in a page that is never shown: the
//! drawer, which hands each back as a picture. Pictures are kept here by
//! their source, so a reply drawn again, or a diagram that stays the same
//! while text streams in around it, is not drawn anew. Until its picture
//! is ready, and wherever pages cannot be shown, a diagram shows as its
//! code.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use base64::Engine as _;
use futures::StreamExt as _;
use gpui::{App, Global, Image, ImageFormat, SharedString, Task, Window};

use crate::rendered::{self, PageColors, Site};
use crate::theme;
use crate::web_view::{self, PageEvent, Surface};

/// At most this many pictures are kept; the longest unseen go first.
const KEPT: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Mermaid,
    Graphviz,
}

impl Kind {
    /// The kind of diagram a code block's language names, if it names one.
    pub fn of_language(language: &str) -> Option<Kind> {
        match language.to_ascii_lowercase().as_str() {
            "mermaid" | "mmd" => Some(Kind::Mermaid),
            "dot" | "graphviz" | "gv" => Some(Kind::Graphviz),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Mermaid => "mermaid",
            Kind::Graphviz => "graphviz",
        }
    }
}

/// What there is to show for a diagram.
pub enum Picture {
    /// The picture, and how wide it is at normal size.
    Drawn { image: Arc<Image>, width: f32 },
    /// Why it could not be drawn.
    Failed(SharedString),
    /// Nothing yet, or nothing ever on this system: its code is shown.
    Waiting,
}

struct Entry {
    kind: Kind,
    source: String,
    /// The theme it is wanted in.
    theme: usize,
    /// The request out for it, if one is.
    asked: Option<u64>,
    /// The theme of the last answer, which may be an older theme's.
    answered: Option<usize>,
    drawn: Option<(Arc<Image>, f32)>,
    failed: Option<SharedString>,
    /// When it was last drawn on screen.
    seen: u64,
}

/// The page that draws, kept by the app (so it closes with the app) in
/// one of its windows.
struct Drawer {
    surface: Surface,
    /// Whether its page has loaded and can be asked.
    ready: bool,
    _answers: Task<()>,
}

impl Global for Drawer {}

#[derive(Default)]
struct State {
    /// By a hash of kind and source.
    entries: HashMap<u64, Entry>,
    /// Requests out, and the entry each is for.
    asked: HashMap<u64, u64>,
    next_request: u64,
    /// Counts frames, to tell which pictures were seen last.
    clock: u64,
    /// Some diagram waits to be asked for.
    waiting: bool,
    /// The drawer could not be opened; diagrams stay as code.
    broken: bool,
    /// Counts the answers that changed what a diagram shows.
    answers: u64,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn key(kind: Kind, source: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    (kind, source).hash(&mut hasher);
    hasher.finish()
}

/// What to show for a diagram of `kind` written as `source`, asking for
/// it to be drawn (in the theme in use) if it has not been. Called while
/// drawing; the windows are drawn again when the picture is ready.
pub fn picture(kind: Kind, source: &str) -> Picture {
    if !web_view::SUPPORTED {
        return Picture::Waiting;
    }
    let theme = theme::active_index();
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let state = &mut *state;
        if state.broken {
            return Picture::Waiting;
        }
        let fresh = || Entry {
            kind,
            source: source.to_string(),
            theme,
            asked: None,
            answered: None,
            drawn: None,
            failed: None,
            seen: 0,
        };
        let entry = state.entries.entry(key(kind, source)).or_insert_with(fresh);
        if entry.kind != kind || entry.source != source {
            *entry = fresh();
        }
        entry.seen = state.clock;
        if entry.theme != theme {
            // Drawn again in the new theme; the old picture shows meanwhile.
            entry.theme = theme;
            entry.asked = None;
        }
        if entry.asked.is_none() && entry.answered != Some(theme) {
            state.waiting = true;
        }
        match (&entry.drawn, &entry.failed) {
            (Some((image, width)), _) => Picture::Drawn {
                image: image.clone(),
                width: *width,
            },
            (None, Some(problem)) => Picture::Failed(problem.clone()),
            (None, None) => Picture::Waiting,
        }
    })
}

/// Whether a diagram of `kind` written as `source` is showing as its
/// picture rather than its code. Unlike [`picture`], asks for nothing.
pub fn is_drawn(kind: Kind, source: &str) -> bool {
    web_view::SUPPORTED
        && STATE.with(|state| {
            let state = state.borrow();
            !state.broken
                && state.entries.get(&key(kind, source)).is_some_and(|entry| {
                    entry.kind == kind && entry.source == source && entry.drawn.is_some()
                })
        })
}

/// Goes up each time a diagram's picture arrives, or word that it could
/// not be drawn, so what is shown in its place may have changed.
pub fn answers() -> u64 {
    STATE.with(|state| state.borrow().answers)
}

/// Sends the diagrams asked for while drawing `window` to be drawn,
/// opening the drawer first if need be. Called once a window is drawn.
pub fn pump(window: &Window, cx: &mut App) {
    let waiting = STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.clock += 1;
        forget_unseen(&mut state);
        state.waiting && !state.broken
    });
    if !waiting {
        return;
    }
    // The drawer lives in a window; once that closes, another takes it.
    let windows = cx.windows();
    let open = cx.try_global::<Drawer>().is_some_and(|drawer| {
        windows
            .iter()
            .any(|handle| drawer.surface.is_in(handle.window_id()))
    });
    if !open {
        STATE.with(|state| {
            let mut state = state.borrow_mut();
            state.asked.clear();
            for entry in state.entries.values_mut() {
                entry.asked = None;
            }
        });
        match open_drawer(window, cx) {
            Ok(drawer) => cx.set_global(drawer),
            Err(problem) => {
                eprintln!("nexus: diagrams cannot be drawn: {problem:#}");
                STATE.with(|state| state.borrow_mut().broken = true);
            }
        }
        // Asked for once its page says it is ready.
        return;
    }
    let drawer = cx.global::<Drawer>();
    if !drawer.ready {
        return;
    }
    let colors = PageColors::current();
    let look = format!(
        "{{ mermaid: {}, text: {}, muted: {} }}",
        rendered::mermaid_theme(&colors),
        rendered::script_string(&colors.text),
        rendered::script_string(&colors.muted),
    );
    let mut script = format!("(() => {{ const look = {look};\n");
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let state = &mut *state;
        for (key, entry) in state.entries.iter_mut() {
            if entry.asked.is_some() || entry.answered == Some(entry.theme) {
                continue;
            }
            let request = state.next_request;
            state.next_request += 1;
            state.asked.insert(request, *key);
            entry.asked = Some(request);
            script.push_str(&format!(
                "nexusDraw({request}, '{}', {}, look);\n",
                entry.kind.name(),
                rendered::script_string(&entry.source),
            ));
        }
        state.waiting = false;
    });
    script.push_str("})();");
    drawer.surface.run(&script);
}

/// Forgets the pictures seen longest ago once there are too many, keeping
/// any seen in the last frame.
fn forget_unseen(state: &mut State) {
    if state.entries.len() <= KEPT {
        return;
    }
    let mut by_age: Vec<(u64, u64)> = state
        .entries
        .iter()
        .map(|(key, entry)| (entry.seen, *key))
        .collect();
    by_age.sort_unstable();
    let recent = state.clock.saturating_sub(1);
    let extra = state.entries.len() - KEPT;
    for (seen, key) in by_age.into_iter().take(extra) {
        if seen < recent {
            state.entries.remove(&key);
        }
    }
    let entries = &state.entries;
    state.asked.retain(|_, key| entries.contains_key(key));
}

fn open_drawer(window: &Window, cx: &mut App) -> anyhow::Result<Drawer> {
    let (sender, mut answers) = futures::channel::mpsc::unbounded();
    let surface = Surface::new(window, Arc::new(Site::drawer()), sender)?;
    let task = cx.spawn(async move |cx| {
        while let Some(event) = answers.next().await {
            let PageEvent::Message(message) = event else {
                continue;
            };
            if cx.update(|cx| answer(message, cx)).is_err() {
                break;
            }
        }
    });
    Ok(Drawer {
        surface,
        ready: false,
        _answers: task,
    })
}

/// Takes what the drawer says: that it is ready, or a picture, or why one
/// could not be drawn.
fn answer(message: serde_json::Value, cx: &mut App) {
    if message["ready"] == true {
        if cx.has_global::<Drawer>() {
            cx.global_mut::<Drawer>().ready = true;
        }
        STATE.with(|state| state.borrow_mut().waiting = true);
        cx.refresh_windows();
        return;
    }
    let changed = STATE.with(|state| {
        let mut state = state.borrow_mut();
        let state = &mut *state;
        let Some(request) = message["drawn"]
            .as_u64()
            .or_else(|| message["failed"].as_u64())
        else {
            return false;
        };
        let Some(key) = state.asked.remove(&request) else {
            return false;
        };
        let Some(entry) = state.entries.get_mut(&key) else {
            return false;
        };
        if entry.asked != Some(request) {
            return false;
        }
        entry.asked = None;
        entry.answered = Some(entry.theme);
        match drawn(&message) {
            Some(picture) => {
                entry.drawn = Some(picture);
                entry.failed = None;
            }
            None => {
                let problem = message["message"]
                    .as_str()
                    .unwrap_or("The picture came back unreadable.");
                entry.drawn = None;
                entry.failed = Some(problem.to_string().into());
            }
        }
        state.answers += 1;
        true
    });
    if changed {
        cx.refresh_windows();
    }
}

/// The picture in a `drawn` answer.
fn drawn(message: &serde_json::Value) -> Option<(Arc<Image>, f32)> {
    let width = message["width"].as_f64()? as f32;
    let image = if let Some(png) = message["png"].as_str() {
        let bytes = base64::engine::general_purpose::STANDARD.decode(png).ok()?;
        Image::from_bytes(ImageFormat::Png, bytes)
    } else {
        let svg = message["svg"].as_str()?;
        Image::from_bytes(ImageFormat::Svg, svg.as_bytes().to_vec())
    };
    (width > 0.).then(|| (Arc::new(image), width))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_blocks_name_their_diagrams() {
        assert_eq!(Kind::of_language("mermaid"), Some(Kind::Mermaid));
        assert_eq!(Kind::of_language("Mermaid"), Some(Kind::Mermaid));
        assert_eq!(Kind::of_language("dot"), Some(Kind::Graphviz));
        assert_eq!(Kind::of_language("graphviz"), Some(Kind::Graphviz));
        assert_eq!(Kind::of_language("rust"), None);
        assert_eq!(Kind::of_language(""), None);
    }

    #[test]
    fn answers_carry_pictures_or_nothing() {
        let png = serde_json::json!({ "drawn": 1, "width": 120.0, "png": "iVBORw0KGgo=" });
        let (image, width) = drawn(&png).unwrap();
        assert_eq!(width, 120.);
        assert_eq!(image.format, ImageFormat::Png);
        assert_eq!(image.bytes, b"\x89PNG\r\n\x1a\n");
        let svg = serde_json::json!({ "drawn": 1, "width": 80, "svg": "<svg/>" });
        assert_eq!(drawn(&svg).unwrap().0.format, ImageFormat::Svg);
        assert!(drawn(&serde_json::json!({ "drawn": 1, "width": 80, "png": "%%" })).is_none());
        assert!(drawn(&serde_json::json!({ "failed": 1, "message": "no" })).is_none());
    }
}
