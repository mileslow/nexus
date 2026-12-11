//! How big the app draws everything. ⌘+ and ⌘− (Ctrl on Windows) step it,
//! like zooming a web page, and it is remembered between launches.
//!
//! Sizes in the code are written for the normal size. Views take [`px`] from
//! here rather than from gpui, so every length they set is multiplied by the
//! scale as they render. A length that came from the screen (an element's
//! bounds, the mouse, a line of text measured at a scaled size) is at the
//! scale already: keep it as `Pixels`, or turn it back with `gpui::px`, so
//! it is not scaled twice. Windows and the buttons the system draws on them
//! keep the system's size.

use std::sync::atomic::{AtomicU32, Ordering};

use gpui::{actions, App, BorrowAppContext as _, Pixels, Window};

use crate::app_state::Store;
use crate::pane::{clamp_zoom, is_normal_zoom, zoomed, ZoomChange};

actions!(nexus, [ZoomIn, ZoomOut, ResetZoom]);

/// The scale, as the bits of an `f32`. Views read it as they render.
static SCALE: AtomicU32 = AtomicU32::new(1f32.to_bits());

/// The scale: 1 is the normal size.
pub fn get() -> f32 {
    f32::from_bits(SCALE.load(Ordering::Relaxed))
}

/// A length given at the normal size, at the current scale.
pub fn px(length: f32) -> Pixels {
    gpui::px(length * get())
}

/// Sets the scale, as at launch from the one saved.
pub fn set(scale: f32) {
    SCALE.store(clamp_zoom(scale).to_bits(), Ordering::Relaxed);
}

/// Steps the scale, saves it and draws every window again at it.
pub fn change(change: ZoomChange, cx: &mut App) {
    let scale = zoomed(get(), change);
    if scale == get() {
        return;
    }
    set(scale);
    cx.update_global::<Store, _>(|store, _| {
        store.set_scale((!is_normal_zoom(scale)).then_some(scale));
    });
    cx.refresh_windows();
}

/// Sizes what a window sets in rems (gpui's own text and spacing steps) to
/// the scale. Each window's root view calls this as it renders.
pub fn apply(window: &mut Window) {
    window.set_rem_size(gpui::px(16. * get()));
}

pub fn register_actions(cx: &mut App) {
    cx.on_action(|_: &ZoomIn, cx| change(ZoomChange::In, cx));
    cx.on_action(|_: &ZoomOut, cx| change(ZoomChange::Out, cx));
    cx.on_action(|_: &ResetZoom, cx| change(ZoomChange::Reset, cx));
}
