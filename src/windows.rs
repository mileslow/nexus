//! Opening windows: the home view, and one window per workspace.

use std::path::{Path, PathBuf};

use gpui::{
    point, prelude::*, px, size, App, Bounds, TitlebarOptions, Window, WindowBounds, WindowOptions,
};

use crate::app_state::{Place, Store};
use crate::home::Home;
use crate::workspace::Workspace;

/// Resolves symlinks so one folder is always one workspace.
pub fn canonical(root: &Path) -> PathBuf {
    crate::platform::canonical(root).unwrap_or_else(|| root.to_path_buf())
}

fn window_options(cx: &mut App) -> WindowOptions {
    // `NEXUS_BACKGROUND=1` opens windows without taking keyboard focus, for
    // launching from scripts.
    let background = std::env::var_os("NEXUS_BACKGROUND").is_some_and(|value| value == "1");
    // Step each new window down and right so it does not hide the last one.
    let step = px(28. * (cx.windows().len() % 8) as f32);
    // Windows does not shrink a window to fit, so on a small screen the
    // title bar would open above the top edge.
    let mut wanted = size(px(1440.), px(900.));
    if let Some(display) = cx.primary_display() {
        let screen = display.bounds().size;
        wanted.width = wanted.width.min(screen.width - px(48.)).max(px(640.));
        wanted.height = wanted.height.min(screen.height - px(96.)).max(px(400.));
    }
    let mut bounds = Bounds::centered(None, wanted, cx);
    bounds.origin = bounds.origin + point(step, step);
    WindowOptions {
        focus: !background,
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("Nexus".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(13.), px(11.))),
        }),
        window_min_size: Some(size(px(640.), px(400.))),
        ..Default::default()
    }
}

fn activate_app(cx: &mut App) {
    if std::env::var_os("NEXUS_BACKGROUND").is_none_or(|value| value != "1") {
        cx.activate(true);
    }
}

/// Opens a new window on the home view.
pub fn open_home_window(cx: &mut App) {
    let options = window_options(cx);
    if let Err(error) = cx.open_window(options, |window, cx| cx.new(|cx| Home::new(window, cx))) {
        eprintln!("nexus: failed to open window: {error:#}");
    }
    activate_app(cx);
}

/// Brings the window already showing `place` to the front, if there is one.
fn focus_existing(place: &Place, cx: &mut App) -> bool {
    let Some(handle) = cx.global::<Store>().window_for(place) else {
        return false;
    };
    handle
        .update(cx, |_, window, _| window.activate_window())
        .is_ok()
}

/// A folder goes by the one spelling every way of naming it shares.
fn resolved(place: Place) -> Place {
    match place {
        Place::Folder(root) => Place::Folder(canonical(&root)),
        machine => machine,
    }
}

/// Opens `root` in its own window, or focuses the window that already has it.
pub fn open_workspace_window(root: &Path, cx: &mut App) {
    open_window(Place::Folder(root.to_path_buf()), cx);
}

/// Opens `place`, a folder or a machine reached over SSH, in its own
/// window, or focuses the window that already has it.
pub fn open_window(place: Place, cx: &mut App) {
    let place = resolved(place);
    if focus_existing(&place, cx) {
        return;
    }
    let options = window_options(cx);
    if let Err(error) = cx.open_window(options, |window, cx| {
        cx.new(|cx| Workspace::new(place.clone(), window, cx))
    }) {
        eprintln!("nexus: failed to open window: {error:#}");
    }
    activate_app(cx);
}

/// Turns the home window into the workspace for `place`, a folder or a
/// machine reached over SSH. If another window already has it, focuses
/// that one and closes this one instead.
pub fn enter(place: Place, window: &mut Window, cx: &mut App) {
    let place = resolved(place);
    if focus_existing(&place, cx) {
        window.remove_window();
        return;
    }
    window.replace_root(cx, |window, cx| Workspace::new(place, window, cx));
}
