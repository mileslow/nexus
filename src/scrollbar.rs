//! A scroll bar for a `gpui::list`, drawn over the list's right edge. Its
//! thumb can be dragged, and pressing the track beside the thumb jumps
//! there.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    canvas, fill, point, size, App, Bounds, CursorStyle, DispatchPhase, HitboxBehavior,
    IntoElement, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Rgba, Styled, Task, Window,
};

use crate::scale::px;
use crate::theme;

/// How wide the strip that takes the pointer is.
const TRACK_WIDTH: f32 = 14.;
/// How wide the thumb is, and how wide while pointed at or dragged.
const THUMB_WIDTH: f32 = 6.;
const THUMB_WIDTH_ACTIVE: f32 = 8.;
/// The thumb's gap from the right edge, and from the top and bottom.
const INSET: f32 = 3.;
/// The shortest the thumb gets, so it can still be grabbed.
const MIN_THUMB: f32 = 28.;
/// How long the list's width has to stay put before its rows are measured
/// again at that width.
const SETTLE: Duration = Duration::from_millis(200);

/// Keeps every row of a list measured, so the bar knows how tall the whole
/// list is, and draws the bar.
pub struct ListScrollbar {
    list: ListState,
    state: Rc<RefCell<State>>,
}

#[derive(Default)]
struct State {
    /// Where in the thumb it was grabbed, while it is being dragged.
    grab: Option<Pixels>,
    /// The width the rows were last all measured at. A list that changes
    /// width forgets its rows' heights; the bar is hidden until they have
    /// been measured again, once the width settles.
    measured_at: Option<Pixels>,
    /// The width the rows are waiting to be measured at, and the wait.
    remeasure: Option<(Pixels, Task<()>)>,
}

impl ListScrollbar {
    pub fn new(list: &ListState) -> Self {
        list.clone().measure_all();
        Self {
            list: list.clone(),
            state: Rc::default(),
        }
    }

    /// Measures rows that were added or changed, unless the list is
    /// changing width, when that waits until it settles.
    pub fn rows_changed(&self) {
        let width = self.list.viewport_bounds().size.width;
        if self.state.borrow().measured_at == Some(width) {
            self.list.clone().measure_all();
        }
    }

    /// The bar, to be placed over the list, filling the same bounds.
    pub fn render(&self) -> impl IntoElement + use<> {
        let list = self.list.clone();
        let state = self.state.clone();
        let paint_list = list.clone();
        let paint_state = state.clone();
        canvas(
            move |bounds, window, cx| {
                let width = list.viewport_bounds().size.width;
                let mut current = state.borrow_mut();
                match current.measured_at {
                    // Every row was measured on the first layout.
                    None => current.measured_at = Some(width),
                    Some(measured) if measured != width => {
                        let waiting = current.remeasure.as_ref().map(|(at, _)| *at);
                        if current.grab.is_none() && waiting != Some(width) {
                            let wait = remeasure(&list, &state, width, window, cx);
                            current.remeasure = Some((width, wait));
                        }
                    }
                    _ => {}
                }
                let track = Bounds::new(
                    point(bounds.right() - px(TRACK_WIDTH), bounds.top()),
                    size(px(TRACK_WIDTH), bounds.size.height),
                );
                let hitbox = window.insert_hitbox(track, HitboxBehavior::Normal);
                (current.measured_at == Some(width), hitbox)
            },
            move |_, (settled, hitbox), window, _| {
                let list = paint_list;
                let state = paint_state;
                let viewport = list.viewport_bounds().size.height;
                let max_scroll = list.max_offset_for_scrollbar().height;
                let scrolled = (-list.scroll_px_offset_for_scrollbar().y).clamp(px(0.), max_scroll);
                let track = hitbox.bounds;
                let length = track.size.height - px(2. * INSET);
                let Some((top, height)) = (settled)
                    .then(|| thumb(length, viewport, viewport + max_scroll, scrolled))
                    .flatten()
                else {
                    return;
                };
                let dragging = state.borrow().grab.is_some();
                let active = dragging || hitbox.is_hovered(window);
                let width = px(if active { THUMB_WIDTH_ACTIVE } else { THUMB_WIDTH });
                let thumb_top = track.top() + px(INSET) + top;
                let rect = Bounds::new(
                    point(track.right() - px(INSET) - width, thumb_top),
                    size(width, height),
                );
                let muted = theme::text_muted();
                let color = Rgba {
                    a: if active { 0.6 } else { 0.4 },
                    ..muted
                };
                window.paint_quad(fill(rect, color).corner_radii(width / 2.));
                window.set_cursor_style(CursorStyle::Arrow, &hitbox);

                // Scrolls so the thumb's top is `y` below the track's top.
                let scroll_to = {
                    let list = list.clone();
                    move |y: Pixels| {
                        let scrolled = scrolled_for(y, length, height, max_scroll);
                        list.set_offset_from_scrollbar(point(px(0.), scrolled));
                    }
                };
                window.on_mouse_event({
                    let state = state.clone();
                    let list = list.clone();
                    let scroll_to = scroll_to.clone();
                    let hitbox = hitbox.clone();
                    move |event: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble
                            || event.button != MouseButton::Left
                            || !hitbox.is_hovered(window)
                        {
                            return;
                        }
                        // Grabbed where it was pressed; pressed beside it,
                        // it jumps to put its middle there.
                        let y = event.position.y - track.top() - px(INSET);
                        let grab = if y >= top && y <= top + height {
                            y - top
                        } else {
                            height / 2.
                        };
                        list.scrollbar_drag_started();
                        state.borrow_mut().grab = Some(grab);
                        scroll_to(y - grab);
                        cx.stop_propagation();
                        window.prevent_default();
                        window.refresh();
                    }
                });
                window.on_mouse_event({
                    let state = state.clone();
                    let hitbox = hitbox.clone();
                    let mut was_hovered = hitbox.is_hovered(window);
                    move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble {
                            return;
                        }
                        let grab = state.borrow().grab;
                        match grab {
                            Some(grab) if event.dragging() => {
                                scroll_to(event.position.y - track.top() - px(INSET) - grab);
                                cx.stop_propagation();
                                window.refresh();
                            }
                            _ => {
                                let hovered = hitbox.is_hovered(window);
                                if hovered != was_hovered {
                                    was_hovered = hovered;
                                    window.refresh();
                                }
                            }
                        }
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                        return;
                    }
                    if state.borrow_mut().grab.take().is_some() {
                        list.scrollbar_drag_ended();
                        cx.stop_propagation();
                        window.refresh();
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

/// Measures every row again once the list has stayed `width` wide for a
/// moment, then shows the bar.
fn remeasure(
    list: &ListState,
    state: &Rc<RefCell<State>>,
    width: Pixels,
    window: &Window,
    cx: &App,
) -> Task<()> {
    let list = list.clone();
    let state = Rc::downgrade(state);
    window.spawn(cx, async move |cx| {
        cx.background_executor().timer(SETTLE).await;
        let Some(state) = state.upgrade() else { return };
        if list.viewport_bounds().size.width != width {
            return;
        }
        // The finished wait is left in place: dropping it here would
        // cancel the task that is running this.
        state.borrow_mut().measured_at = Some(width);
        list.clone().measure_all();
        let _ = cx.update(|window, _| window.refresh());
    })
}

/// The thumb's top and height along a track `length` long, for a list that
/// shows `viewport` of its `content` and is scrolled `scrolled` down. None
/// when the whole list fits.
fn thumb(length: Pixels, viewport: Pixels, content: Pixels, scrolled: Pixels) -> Option<(Pixels, Pixels)> {
    let max_scroll = content - viewport;
    if max_scroll <= px(0.5) || length <= px(MIN_THUMB) {
        return None;
    }
    let height = (length * (viewport / content)).max(px(MIN_THUMB));
    let top = (length - height) * (scrolled / max_scroll).clamp(0., 1.);
    Some((top, height))
}

/// How far down to scroll for the thumb's top to be `top` along the track.
fn scrolled_for(top: Pixels, length: Pixels, height: Pixels, max_scroll: Pixels) -> Pixels {
    let room = length - height;
    if room <= px(0.) {
        return px(0.);
    }
    max_scroll * (top / room).clamp(0., 1.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_thumb_shows_how_much_is_in_view_and_where() {
        // A quarter of the list in view, scrolled to the top, the middle
        // and the end.
        assert_eq!(thumb(px(400.), px(100.), px(400.), px(0.)), Some((px(0.), px(100.))));
        assert_eq!(thumb(px(400.), px(100.), px(400.), px(150.)), Some((px(150.), px(100.))));
        assert_eq!(thumb(px(400.), px(100.), px(400.), px(300.)), Some((px(300.), px(100.))));
        // A list that fits has no thumb.
        assert_eq!(thumb(px(400.), px(400.), px(400.), px(0.)), None);
        // A very long list keeps a thumb big enough to grab.
        let (_, height) = thumb(px(400.), px(100.), px(100_000.), px(0.)).unwrap();
        assert_eq!(height, px(MIN_THUMB));
    }

    #[test]
    fn dragging_the_thumb_scrolls_in_proportion() {
        // The thumb, 100 of a 400 track, moved halfway down its 300 of room.
        assert_eq!(scrolled_for(px(150.), px(400.), px(100.), px(300.)), px(150.));
        // Past either end stops at that end.
        assert_eq!(scrolled_for(px(-20.), px(400.), px(100.), px(300.)), px(0.));
        assert_eq!(scrolled_for(px(999.), px(400.), px(100.), px(300.)), px(300.));
    }
}
