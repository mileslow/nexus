//! A web page drawn over part of a window: how the file viewer shows HTML,
//! SVG, PDFs, diagrams, tables and notebooks as they look (what each page
//! holds is [`crate::rendered`]'s business).
//!
//! The page is the system's own web view (WebKit, on a Mac), a native view
//! laid over GPUI's drawing, which GPUI cannot draw on top of. So it is
//! placed anew each frame: the view showing it says where it goes while
//! painting ([`Surface::place`]), menus and panels that could cover it say
//! where they are ([`cover`]), and once everything else is painted
//! ([`frame_end`], last in the workspace) each page is moved to its place
//! and shown, or hidden when nothing placed it or something covers it.
//!
//! Only a Mac has these for now; elsewhere [`Surface::new`] says so, and
//! the viewer shows the file's text as before.

use std::sync::Arc;

use futures::channel::mpsc::UnboundedSender;
use gpui::{canvas, deferred, prelude::*, Bounds, Pixels, Window};

use crate::rendered::Site;

/// Whether this system can show pages at all.
pub const SUPPORTED: bool = cfg!(target_os = "macos");

/// What a page tells the view showing it.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub enum PageEvent {
    /// The page was clicked: the viewer should take the keyboard.
    Focus,
    /// A link was followed, or a new window asked for, to this address.
    Open(String),
    /// Anything else the page's own script posted, as JSON.
    Message(serde_json::Value),
}

/// Marks where an overlay (a menu, a panel) is drawn, so no page shows
/// through it. Lay it over the overlay, as the last child of its box.
pub fn cover() -> impl IntoElement {
    canvas(|_, _, _| (), |bounds, _, window, _| imp::occlude(window, bounds))
        .absolute()
        .top_0()
        .left_0()
        .size_full()
}

/// Shows each of the window's pages where it was placed this frame, and
/// hides the rest. Put it last in the window's root, once.
pub fn frame_end() -> impl IntoElement {
    deferred(
        canvas(|_, _, _| (), |_, _, window, cx| {
            // Diagrams in Markdown asked for while drawing go to be drawn.
            crate::diagrams::pump(window, cx);
            imp::settle(window);
        })
            .absolute()
            .size(gpui::px(0.)),
    )
    // After every other deferred draw: menus say where they are first.
    .with_priority(usize::MAX)
}

/// One page, shown in one place of one window. Clones show the same page,
/// which closes when the last goes.
#[derive(Clone)]
pub struct Surface(imp::Surface);

impl Surface {
    /// Opens `site`'s page in `window`, hidden until it is placed. What the
    /// page says comes through `events`.
    pub fn new(
        window: &Window,
        site: Arc<Site>,
        events: UnboundedSender<PageEvent>,
    ) -> anyhow::Result<Self> {
        imp::Surface::new(window, site, events).map(Surface)
    }

    /// Where the page goes this frame, in the window's coordinates. Called
    /// while painting.
    pub fn place(&self, bounds: Bounds<Pixels>) {
        self.0.place(bounds);
    }

    /// Shows the page again from its start, as for a file that changed.
    pub fn reload(&self) {
        self.0.reload();
    }

    /// Draws the page this much larger than normal.
    pub fn zoom(&self, zoom: f32) {
        self.0.zoom(zoom);
    }

    /// Gives the page the keyboard.
    pub fn focus(&self) {
        self.0.focus();
    }

    /// Takes the keyboard back for the rest of the window, if the page has
    /// it.
    pub fn unfocus(&self) {
        self.0.unfocus();
    }

    /// Does what an Edit menu command does, in the page.
    pub fn edit(&self, command: EditCommand) {
        self.0.edit(command);
    }

    /// Runs `script` in the page.
    pub fn run(&self, script: &str) {
        self.0.run(script);
    }

    /// Whether the window the page is in is `window`.
    pub fn is_in(&self, window: gpui::WindowId) -> bool {
        self.0.is_in(window)
    }
}

/// The Edit menu's commands, as a page takes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditCommand {
    Copy,
    Cut,
    Paste,
    SelectAll,
    Undo,
    Redo,
}

#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::ffi::c_void;
    use std::ptr::NonNull;
    use std::rc::{Rc, Weak};
    use std::sync::Arc;

    use anyhow::Context as _;
    use futures::channel::mpsc::UnboundedSender;
    use gpui::{Bounds, Pixels, Window, WindowId};
    use objc::runtime::{Object, BOOL, YES};
    use objc::{class, msg_send, sel, sel_impl};
    use wry::dpi::{LogicalPosition, LogicalSize};
    use wry::http::{header, Response};
    use wry::raw_window_handle as rwh;
    use wry::{NewWindowResponse, Rect, WebView, WebViewBuilder, WebViewExtMacOS};

    use super::PageEvent;
    use crate::rendered::{Site, PAGE_SCRIPT, SCHEME};

    struct Shared {
        webview: WebView,
        window: WindowId,
        /// GPUI's own view, which has the keyboard when the page doesn't.
        gpui_view: NonNull<Object>,
        /// Where a host placed the page this frame.
        placed: Cell<Option<Bounds<Pixels>>>,
        /// Where it is showing, if it is.
        shown: Cell<Option<Bounds<Pixels>>>,
        zoom: Cell<f32>,
    }

    thread_local! {
        static LIVE: RefCell<Vec<Weak<Shared>>> = const { RefCell::new(Vec::new()) };
        /// What overlays cover this frame, by window.
        static COVERED: RefCell<Vec<(WindowId, Bounds<Pixels>)>> = const { RefCell::new(Vec::new()) };
    }

    #[derive(Clone)]
    pub struct Surface(Rc<Shared>);

    /// The window's content view, where pages go: beside GPUI's view
    /// rather than inside it, as a view that hosts a layer, as GPUI's
    /// does, should have no views of its own.
    struct Parent(NonNull<c_void>);

    impl rwh::HasWindowHandle for Parent {
        fn window_handle(&self) -> Result<rwh::WindowHandle<'_>, rwh::HandleError> {
            let handle = rwh::RawWindowHandle::AppKit(rwh::AppKitWindowHandle::new(self.0));
            // SAFETY: the content view outlives this borrow; it is the
            // window's for as long as the window is open.
            Ok(unsafe { rwh::WindowHandle::borrow_raw(handle) })
        }
    }

    /// GPUI's view in `window`.
    fn gpui_view(window: &Window) -> Option<NonNull<Object>> {
        let handle = rwh::HasWindowHandle::window_handle(window).ok()?;
        match handle.as_raw() {
            rwh::RawWindowHandle::AppKit(appkit) => Some(appkit.ns_view.cast()),
            _ => None,
        }
    }

    impl Surface {
        pub fn new(
            window: &Window,
            site: Arc<Site>,
            events: UnboundedSender<PageEvent>,
        ) -> anyhow::Result<Self> {
            let gpui_view = gpui_view(window).context("The window has no view to show it in")?;
            let content: *mut Object = unsafe { msg_send![gpui_view.as_ptr(), superview] };
            let parent = Parent(NonNull::new(content.cast()).context("The window has no content view")?);
            let start = site.start();
            let themed = site.themed();
            let ipc_events = events.clone();
            let window_events = events;
            let webview = WebViewBuilder::new()
                .with_asynchronous_custom_protocol(SCHEME.into(), move |_, request, responder| {
                    let site = site.clone();
                    let path = request.uri().path().to_string();
                    // Files are read off the main thread: a PDF can be big.
                    std::thread::spawn(move || {
                        let reply = site.respond(&path);
                        let response = Response::builder()
                            .status(reply.status)
                            .header(header::CONTENT_TYPE, reply.mime)
                            .header(header::CACHE_CONTROL, "no-store")
                            .body(reply.body);
                        match response {
                            Ok(response) => responder.respond(response),
                            Err(_) => responder.respond(Response::new(Vec::new())),
                        }
                    });
                })
                .with_ipc_handler(move |request| {
                    let Ok(message) = serde_json::from_str::<serde_json::Value>(request.body())
                    else {
                        return;
                    };
                    let event = if message["focus"] == true {
                        PageEvent::Focus
                    } else if let Some(address) = message["open"].as_str() {
                        PageEvent::Open(address.to_string())
                    } else {
                        PageEvent::Message(message)
                    };
                    let _ = ipc_events.unbounded_send(event);
                })
                .with_new_window_req_handler(move |address, _| {
                    let _ = window_events.unbounded_send(PageEvent::Open(address));
                    NewWindowResponse::Deny
                })
                .with_initialization_script_for_main_only(PAGE_SCRIPT, true)
                // Files dropped on the page are not opened in it.
                .with_drag_drop_handler(|_| true)
                .with_accept_first_mouse(true)
                .with_back_forward_navigation_gestures(false)
                // Neither shown nor given the keyboard until placed and
                // clicked; a page given the keyboard as it opens would
                // also bring Nexus to the front.
                .with_visible(false)
                .with_focused(false)
                // A page made here paints the theme's ground; until it
                // does, the viewer's shows through.
                .with_transparent(themed)
                .with_bounds(Rect {
                    position: LogicalPosition::new(0., 0.).into(),
                    size: LogicalSize::new(1., 1.).into(),
                })
                .with_url(start)
                .build_as_child(&parent)
                .context("The page could not be opened")?;
            unsafe {
                // Pinch to zoom, as in a browser.
                let native: *const _ = &*webview.webview();
                let _: () = msg_send![native as *mut Object, setAllowsMagnification: YES];
            }
            let shared = Rc::new(Shared {
                webview,
                window: window.window_handle().window_id(),
                gpui_view,
                placed: Cell::new(None),
                shown: Cell::new(None),
                zoom: Cell::new(1.),
            });
            LIVE.with(|live| live.borrow_mut().push(Rc::downgrade(&shared)));
            Ok(Surface(shared))
        }

        pub fn place(&self, bounds: Bounds<Pixels>) {
            self.0.placed.set(Some(bounds));
        }

        pub fn reload(&self) {
            let _ = self.0.webview.reload();
        }

        pub fn zoom(&self, zoom: f32) {
            if self.0.zoom.replace(zoom) != zoom {
                let _ = self.0.webview.zoom(zoom as f64);
            }
        }

        pub fn focus(&self) {
            if self.0.shown.get().is_some() {
                let _ = self.0.webview.focus();
            }
        }

        pub fn unfocus(&self) {
            unsafe {
                let gpui_view = self.0.gpui_view.as_ptr();
                let window: *mut Object = msg_send![gpui_view, window];
                if window.is_null() {
                    return;
                }
                let responder: *mut Object = msg_send![window, firstResponder];
                if responder.is_null() {
                    return;
                }
                let is_view: BOOL = msg_send![responder, isKindOfClass: class!(NSView)];
                if is_view != YES {
                    return;
                }
                let page: *const _ = &*self.0.webview.webview();
                let in_page: BOOL = msg_send![responder, isDescendantOf: page as *mut Object];
                if in_page == YES {
                    let _: BOOL = msg_send![window, makeFirstResponder: gpui_view];
                }
            }
        }

        pub fn edit(&self, command: super::EditCommand) {
            use super::EditCommand::*;
            // Sent as the menu sends it, to whatever in the page has the
            // keyboard, which the page is given first.
            self.focus();
            let action = match command {
                Copy => sel!(copy:),
                Cut => sel!(cut:),
                Paste => sel!(paste:),
                SelectAll => sel!(selectAll:),
                Undo => sel!(undo:),
                Redo => sel!(redo:),
            };
            unsafe {
                let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
                let nothing: *mut Object = std::ptr::null_mut();
                let _: BOOL = msg_send![app, sendAction: action to: nothing from: nothing];
            }
        }

        pub fn run(&self, script: &str) {
            let _ = self.0.webview.evaluate_script(script);
        }

        pub fn is_in(&self, window: WindowId) -> bool {
            self.0.window == window
        }
    }

    impl Shared {
        fn show(&self, at: Option<Bounds<Pixels>>) {
            match at {
                Some(bounds) => {
                    if self.shown.get() != Some(bounds) {
                        let _ = self.webview.set_bounds(Rect {
                            position: LogicalPosition::new(
                                f32::from(bounds.origin.x) as f64,
                                f32::from(bounds.origin.y) as f64,
                            )
                            .into(),
                            size: LogicalSize::new(
                                f32::from(bounds.size.width) as f64,
                                f32::from(bounds.size.height) as f64,
                            )
                            .into(),
                        });
                    }
                    if self.shown.replace(Some(bounds)).is_none() {
                        let _ = self.webview.set_visible(true);
                    }
                }
                None => {
                    if self.shown.take().is_some() {
                        let _ = self.webview.set_visible(false);
                    }
                }
            }
        }
    }

    pub fn occlude(window: &Window, bounds: Bounds<Pixels>) {
        let id = window.window_handle().window_id();
        COVERED.with(|covered| covered.borrow_mut().push((id, bounds)));
    }

    pub fn settle(window: &Window) {
        let id = window.window_handle().window_id();
        let covers: Vec<Bounds<Pixels>> = COVERED.with(|covered| {
            let mut covered = covered.borrow_mut();
            let mine = covered
                .iter()
                .filter(|(window, _)| *window == id)
                .map(|(_, bounds)| *bounds)
                .collect();
            covered.retain(|(window, _)| *window != id);
            mine
        });
        let pages: Vec<Rc<Shared>> = LIVE.with(|live| {
            let mut live = live.borrow_mut();
            live.retain(|page| page.strong_count() > 0);
            live.iter().filter_map(Weak::upgrade).collect()
        });
        for page in pages.into_iter().filter(|page| page.window == id) {
            let at = page.placed.take().filter(|bounds| {
                bounds.size.width >= gpui::px(2.)
                    && bounds.size.height >= gpui::px(2.)
                    && !covers.iter().any(|cover| cover.intersects(bounds))
            });
            page.show(at);
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::sync::Arc;

    use futures::channel::mpsc::UnboundedSender;
    use gpui::{Bounds, Pixels, Window};

    use super::PageEvent;
    use crate::rendered::Site;

    #[derive(Clone)]
    pub enum Surface {}

    impl Surface {
        pub fn new(
            _: &Window,
            _: Arc<Site>,
            _: UnboundedSender<PageEvent>,
        ) -> anyhow::Result<Self> {
            anyhow::bail!("Pages can only be shown on a Mac for now")
        }

        pub fn place(&self, _: Bounds<Pixels>) {
            match *self {}
        }

        pub fn reload(&self) {
            match *self {}
        }

        pub fn zoom(&self, _: f32) {
            match *self {}
        }

        pub fn focus(&self) {
            match *self {}
        }

        pub fn unfocus(&self) {
            match *self {}
        }

        pub fn edit(&self, _: super::EditCommand) {
            match *self {}
        }

        pub fn run(&self, _: &str) {
            match *self {}
        }

        pub fn is_in(&self, _: gpui::WindowId) -> bool {
            match *self {}
        }
    }

    pub fn occlude(_: &Window, _: Bounds<Pixels>) {}

    pub fn settle(_: &Window) {}
}
