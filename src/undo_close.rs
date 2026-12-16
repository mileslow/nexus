//! `⌘Z` brings back what was closed by accident, as in Safari: the tab
//! closed last, or a window. Each window keeps its own closed tabs (see
//! `Workspace`); closed windows are kept here, for any window to reopen.

use std::time::Instant;

use gpui::{actions, AnyWindowHandle, App, Global, Keystroke};

use crate::app_state::Place;
use crate::platform::keys;
use crate::windows;

actions!(nexus, [UndoClose]);

/// The shortcut that brings back what closed. On Windows `Ctrl+Z` belongs
/// to the shell in the terminal.
pub const SHORTCUT: &str = keys("cmd-z", "ctrl-shift-z");

/// How many closed windows are kept to reopen.
const WINDOWS_KEPT: usize = 10;

/// What was closed last.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Close {
    /// A tab, in this window.
    Tab(AnyWindowHandle),
    Window,
}

#[derive(Default)]
struct Closed {
    /// The close nothing has been typed since. While there is one, `⌘Z`
    /// undoes it even where it would otherwise undo typing, such as a
    /// chat's message box: closing came last.
    last: Option<Close>,
    /// Windows that were closed, last closed last, with when.
    windows: Vec<(Place, Instant)>,
}

impl Global for Closed {}

pub fn init(cx: &mut App) {
    cx.set_global(Closed::default());
    // A window with no closed tab of its own to bring back, or the home
    // view, which has none, passes `⌘Z` on to here.
    cx.on_action(|_: &UndoClose, cx| reopen_window(cx));
    cx.intercept_keystrokes(|event, window, cx| {
        let keystroke = &event.keystroke;
        if is_modifier(keystroke) {
            return;
        }
        let closed = cx.default_global::<Closed>();
        if !is_shortcut(keystroke) {
            // Typing after a close makes the typing the thing to undo.
            closed.last = None;
            return;
        }
        let here = match closed.last {
            Some(Close::Tab(handle)) => handle == window.window_handle(),
            Some(Close::Window) => true,
            None => false,
        };
        if here {
            window.dispatch_action(Box::new(UndoClose), cx);
            cx.stop_propagation();
        }
    })
    .detach();
}

/// A tab in `window` was closed by hand.
pub fn tab_closed(window: AnyWindowHandle, cx: &mut App) {
    cx.default_global::<Closed>().last = Some(Close::Tab(window));
}

/// `window` has brought back every tab it had closed: `⌘Z` there no longer
/// comes ahead of undoing typing.
pub fn tabs_used_up(window: AnyWindowHandle, cx: &mut App) {
    let closed = cx.default_global::<Closed>();
    if closed.last == Some(Close::Tab(window)) {
        closed.last = None;
    }
}

/// The window on `place` was closed by hand.
pub fn window_closed(place: Place, cx: &mut App) {
    let closed = cx.default_global::<Closed>();
    remember(&mut closed.windows, place, Instant::now());
    closed.last = Some(Close::Window);
}

/// The window on `place` opened: it is no longer waiting to be reopened.
pub fn window_opened(place: &Place, cx: &mut App) {
    let closed = cx.default_global::<Closed>();
    closed.windows.retain(|(kept, _)| kept != place);
    if closed.windows.is_empty() && closed.last == Some(Close::Window) {
        closed.last = None;
    }
}

/// When the window that closed last did, if one is waiting to be reopened.
pub fn newest_window(cx: &App) -> Option<Instant> {
    cx.try_global::<Closed>()?
        .windows
        .last()
        .map(|(_, at)| *at)
}

/// Reopens the window closed last, the way it was left: its terminals start
/// in their folders again and its chats are resumed.
fn reopen_window(cx: &mut App) {
    let closed = cx.default_global::<Closed>();
    let Some((place, _)) = closed.windows.pop() else {
        return;
    };
    if closed.windows.is_empty() && closed.last == Some(Close::Window) {
        closed.last = None;
    }
    windows::open_window(place, cx);
}

/// Adds a closed window to the list, once, keeping the last few.
fn remember(windows: &mut Vec<(Place, Instant)>, place: Place, at: Instant) {
    windows.retain(|(kept, _)| *kept != place);
    windows.push((place, at));
    if windows.len() > WINDOWS_KEPT {
        windows.remove(0);
    }
}

fn is_shortcut(keystroke: &Keystroke) -> bool {
    Keystroke::parse(SHORTCUT).is_ok_and(|shortcut| {
        shortcut.key == keystroke.key && shortcut.modifiers == keystroke.modifiers
    })
}

/// A modifier pressed and let go by itself, which types nothing.
fn is_modifier(keystroke: &Keystroke) -> bool {
    matches!(
        keystroke.key.as_str(),
        "shift" | "control" | "alt" | "platform" | "function"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    fn key(source: &str) -> Keystroke {
        Keystroke::parse(source).unwrap()
    }

    #[test]
    fn only_the_shortcut_itself_undoes_a_close() {
        assert!(is_shortcut(&key(SHORTCUT)));
        if cfg!(target_os = "macos") {
            assert!(!is_shortcut(&key("cmd-shift-z")), "that is redo");
            assert!(!is_shortcut(&key("ctrl-z")));
        }
        assert!(!is_shortcut(&key("z")));
        assert!(is_modifier(&key("shift")));
        assert!(!is_modifier(&key("a")));
    }

    #[test]
    fn closed_windows_are_kept_once_each_newest_last() {
        let folder = |name: &str| Place::Folder(PathBuf::from(name));
        let start = Instant::now();
        let mut windows = Vec::new();
        remember(&mut windows, folder("/a"), start);
        remember(&mut windows, folder("/b"), start + Duration::from_secs(1));
        remember(&mut windows, folder("/a"), start + Duration::from_secs(2));
        let places: Vec<_> = windows.iter().map(|(place, _)| place.clone()).collect();
        assert_eq!(places, [folder("/b"), folder("/a")]);

        for index in 0..WINDOWS_KEPT + 3 {
            remember(&mut windows, folder(&format!("/{index}")), start);
        }
        assert_eq!(windows.len(), WINDOWS_KEPT);
        assert_eq!(
            windows.last().map(|(place, _)| place.clone()),
            Some(folder(&format!("/{}", WINDOWS_KEPT + 2)))
        );
    }
}
