//! Icons are small inline SVGs served through GPUI's asset pipeline.

use std::borrow::Cow;

use gpui::{svg, AssetSource, Hsla, Pixels, SharedString, Styled, Svg};

macro_rules! icon_svg {
    ($body:expr) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round">"#,
            $body,
            "</svg>"
        )
    };
}

const ICONS: &[(&str, &str)] = &[
    (
        "chevron-right",
        icon_svg!(r#"<path d="M6 3.5 10.5 8 6 12.5"/>"#),
    ),
    (
        "arrow-up",
        icon_svg!(r#"<path d="M8 13V3M3.5 7.500 8 3l4.500 4.500"/>"#),
    ),
    (
        "arrow-down",
        icon_svg!(r#"<path d="M8 3v10M3.500 8.500 8 13l4.500-4.500"/>"#),
    ),
    (
        "arrow-left",
        icon_svg!(r#"<path d="M13 8H3M7.500 3.500 3 8l4.500 4.500"/>"#),
    ),
    (
        "arrow-right",
        icon_svg!(r#"<path d="M3 8h10M8.500 3.500 13 8l-4.500 4.500"/>"#),
    ),
    (
        "check",
        icon_svg!(r#"<path d="M3.500 8.500 6.500 11.500 12.500 4.500"/>"#),
    ),
    (
        "palette",
        icon_svg!(
            r#"<path d="M8 1.800a6.200 6.200 0 1 0 0 12.400c.900 0 1.400-.700 1.400-1.400 0-.400-.200-.700-.400-1-.200-.300-.400-.600-.400-1 0-.800.600-1.400 1.400-1.400h1.700c1.400 0 2.500-1.100 2.500-2.500 0-2.800-2.800-5.100-6.200-5.100z"/><circle cx="5" cy="7.500" r=".500"/><circle cx="7.200" cy="4.800" r=".500"/><circle cx="10.300" cy="5.200" r=".500"/>"#
        ),
    ),
    (
        "chevron-up",
        icon_svg!(r#"<path d="M3.5 10 8 5.5 12.5 10"/>"#),
    ),
    (
        "chevron-left",
        icon_svg!(r#"<path d="M10 3.5 5.5 8 10 12.5"/>"#),
    ),
    (
        "chevron-down",
        icon_svg!(r#"<path d="M3.5 6 8 10.5 12.5 6"/>"#),
    ),
    (
        "folder",
        icon_svg!(
            r#"<path d="M1.8 4.2c0-.7.5-1.2 1.2-1.2h3l1.4 1.6H13c.7 0 1.2.5 1.2 1.2v6c0 .7-.5 1.2-1.2 1.2H3c-.7 0-1.2-.5-1.2-1.2z"/>"#
        ),
    ),
    (
        "file",
        icon_svg!(
            r#"<path d="M4 1.8h5l3.2 3.2v8c0 .7-.5 1.2-1.2 1.2H4c-.7 0-1.2-.5-1.2-1.2V3c0-.7.5-1.2 1.2-1.2z"/><path d="M9 1.8V5h3.2"/>"#
        ),
    ),
    (
        "image",
        icon_svg!(
            r#"<rect x="1.8" y="2.6" width="12.4" height="10.8" rx="1.6"/><circle cx="5.6" cy="6.2" r="1.1"/><path d="M2.2 12l3.6-3.2 2.4 2 2.4-2 3.4 3"/>"#
        ),
    ),
    (
        "terminal",
        icon_svg!(
            r#"<rect x="1.6" y="2.6" width="12.8" height="10.8" rx="1.6"/><path d="M4.4 6.2 6.6 8l-2.2 1.8M8.4 10h3"/>"#
        ),
    ),
    (
        "server",
        icon_svg!(
            r#"<rect x="1.8" y="2.4" width="12.4" height="4.6" rx="1.4"/><rect x="1.8" y="9" width="12.4" height="4.6" rx="1.4"/><path d="M4.6 4.7h.01M4.6 11.3h.01"/>"#
        ),
    ),
    ("plus", icon_svg!(r#"<path d="M8 3v10M3 8h10"/>"#)),
    ("close", icon_svg!(r#"<path d="M4 4l8 8M12 4l-8 8"/>"#)),
    (
        "copy",
        icon_svg!(
            r#"<rect x="5.500" y="5.500" width="8" height="8" rx="1.500"/><path d="M10.500 5.500V4A1.500 1.500 0 0 0 9 2.500H4A1.500 1.500 0 0 0 2.500 4v5A1.500 1.500 0 0 0 4 10.500h1.500"/>"#
        ),
    ),
    (
        "bookmark",
        icon_svg!(r#"<path d="M4.500 2.500h7v11L8 10.800 4.500 13.500z"/>"#),
    ),
    (
        "bookmark-filled",
        icon_svg!(r#"<path fill="black" d="M4.500 2.500h7v11L8 10.800 4.500 13.500z"/>"#),
    ),
    (
        "pin",
        icon_svg!(r#"<path d="M5.800 2.500h4.400L9.600 6.500l2.400 2.800H4l2.400-2.800zM8 9.300v4.200"/>"#),
    ),
    (
        "pin-filled",
        icon_svg!(
            r#"<path fill="black" d="M5.800 2.500h4.400L9.600 6.500l2.400 2.800H4l2.400-2.800z"/><path d="M8 9.300v4.200"/>"#
        ),
    ),
    (
        "menu",
        icon_svg!(r#"<path d="M2.500 4.500h11M2.500 8h11M2.500 11.500h11"/>"#),
    ),
    ("window-minimize", icon_svg!(r#"<path d="M3 8h10"/>"#)),
    (
        "window-maximize",
        icon_svg!(r#"<rect x="3.500" y="3.500" width="9" height="9" rx="1"/>"#),
    ),
    (
        "window-restore",
        icon_svg!(
            r#"<rect x="3" y="5.500" width="7.500" height="7.500" rx="1"/><path d="M5.500 5.500V4a1 1 0 0 1 1-1H12a1 1 0 0 1 1 1v5.500a1 1 0 0 1-1 1h-1.500"/>"#
        ),
    ),
    (
        "split-right",
        icon_svg!(
            r#"<rect x="1.6" y="2.6" width="12.8" height="10.8" rx="1.6"/><path d="M8 2.6v10.8"/>"#
        ),
    ),
    (
        "split-down",
        icon_svg!(
            r#"<rect x="1.6" y="2.6" width="12.8" height="10.8" rx="1.6"/><path d="M1.6 8h12.8"/>"#
        ),
    ),
    (
        "search",
        icon_svg!(r#"<circle cx="7" cy="7" r="4.2"/><path d="m10.2 10.2 3.2 3.2"/>"#),
    ),
    (
        "chat",
        icon_svg!(
            r#"<path d="M2 4c0-.7.5-1.2 1.2-1.2h9.6c.7 0 1.2.5 1.2 1.2v6c0 .7-.5 1.2-1.2 1.2H7l-3 2.4v-2.4h-.8C2.5 11.2 2 10.700 2 10z"/>"#
        ),
    ),
    (
        "sidebar",
        icon_svg!(
            r#"<rect x="1.6" y="2.6" width="12.8" height="10.8" rx="1.6"/><path d="M6 2.6v10.8"/>"#
        ),
    ),
    (
        "refresh",
        icon_svg!(r#"<path d="M13 8a5 5 0 1 1-1.5-3.600M13 2.800v2.800h-2.800"/>"#),
    ),
    (
        "folder-open",
        icon_svg!(
            r#"<path d="M1.800 12V4.200c0-.7.5-1.2 1.2-1.2h3l1.400 1.600H12c.7 0 1.200.5 1.200 1.200V7"/><path d="M1.800 12l1.800-4.400c.2-.4.500-.6.900-.6h9.100c.6 0 1 .6.8 1.200L13 12c-.2.600-.6 1-1.200 1H3c-.7 0-1.200-.4-1.200-1z"/>"#
        ),
    ),
    (
        "sparkle",
        icon_svg!(
            r#"<path d="M8 1.800 9.500 6.500 14.200 8 9.500 9.500 8 14.200 6.500 9.500 1.800 8 6.500 6.500z"/>"#
        ),
    ),
    (
        "lightbulb",
        icon_svg!(
            r#"<path d="M6 12.200h4M6.600 14.200h2.800M5.600 10.200C4.400 9.300 3.700 8 3.700 6.600a4.300 4.300 0 0 1 8.600 0c0 1.400-.7 2.700-1.900 3.600v.6H5.600z"/>"#
        ),
    ),
    (
        "eye",
        icon_svg!(
            r#"<path d="M1.600 8S4 3.600 8 3.600 14.400 8 14.400 8 12 12.400 8 12.400 1.600 8 1.600 8z"/><circle cx="8" cy="8" r="2"/>"#
        ),
    ),
    (
        "pencil",
        icon_svg!(r#"<path d="M10.600 2.600l2.800 2.800-8 8H2.600v-2.800zM9 4.200l2.800 2.800"/>"#),
    ),
    (
        "file-plus",
        icon_svg!(
            r#"<path d="M9 1.800H4.200c-.7 0-1.200.5-1.200 1.200v10c0 .7.5 1.200 1.200 1.200h7.600c.7 0 1.200-.5 1.200-1.200V5.800z"/><path d="M9 1.800v4h4M8 8.200v4M6 10.200h4"/>"#
        ),
    ),
    (
        "trash",
        icon_svg!(
            r#"<path d="M2.600 4.200h10.800M6.200 4.200V2.600h3.600v1.600M4 4.200l.7 9.200h6.600l.7-9.200M6.600 6.800v4.200M9.400 6.800v4.200"/>"#
        ),
    ),
    (
        "globe",
        icon_svg!(
            r#"<circle cx="8" cy="8" r="6"/><path d="M2 8h12M8 2c1.700 1.700 2.400 3.700 2.400 6S9.700 12.300 8 14C6.300 12.300 5.600 10.300 5.600 8S6.300 3.700 8 2z"/>"#
        ),
    ),
    (
        "checklist",
        icon_svg!(r#"<path d="M2.400 4l1.200 1.200L5.800 3M2.400 9.600l1.200 1.200 2.200-2.200M8 4.200h5.600M8 9.800h5.600"/>"#),
    ),
    (
        "plug",
        icon_svg!(
            r#"<path d="M6 1.800v3M10 1.800v3M4.200 4.800h7.600V7a3.800 3.800 0 0 1-7.600 0zM8 10.800v3.400"/>"#
        ),
    ),
    (
        "tool",
        icon_svg!(
            r#"<path d="M10.200 2.200a3.200 3.200 0 0 0-3.900 4.200L2.200 10.500a1.200 1.200 0 0 0 0 1.700l1.600 1.600a1.200 1.200 0 0 0 1.700 0l4.100-4.100a3.200 3.200 0 0 0 4.200-3.900l-2 2-1.900-.4-.4-1.900z"/>"#
        ),
    ),
    (
        "circle-alert",
        icon_svg!(r#"<circle cx="8" cy="8" r="6"/><path d="M8 5v3.400M8 10.900v.1"/>"#),
    ),
    ("circle", icon_svg!(r#"<circle cx="8" cy="8" r="5.600"/>"#)),
    (
        "circle-check",
        icon_svg!(r#"<circle cx="8" cy="8" r="5.600"/><path d="M5.600 8.200l1.600 1.600 3.200-3.400"/>"#),
    ),
    (
        "circle-dot",
        icon_svg!(
            r#"<circle cx="8" cy="8" r="5.600"/><circle cx="8" cy="8" r="2" fill="black" stroke="none"/>"#
        ),
    ),
    (
        "shield",
        icon_svg!(
            r#"<path d="M8 1.800l5 1.900v3.900c0 3.200-2.100 5.600-5 6.600-2.900-1-5-3.400-5-6.600V3.700z"/>"#
        ),
    ),
    (
        "stop",
        icon_svg!(r#"<rect x="4" y="4" width="8" height="8" rx="1.400" fill="black"/>"#),
    ),
    (
        "external",
        icon_svg!(
            r#"<path d="M9.400 2.400h4.200v4.200M13.600 2.400 7.800 8.200M12 9.400v3c0 .7-.5 1.200-1.200 1.200H3.600c-.7 0-1.200-.5-1.200-1.200V5.200c0-.7.5-1.200 1.200-1.200h3"/>"#
        ),
    ),
    ("minus", icon_svg!(r#"<path d="M3 8h10"/>"#)),
    // An arrow going back, for putting a file back as it was.
    (
        "discard",
        icon_svg!(
            r#"<path d="M5.400 3.400 2.800 6l2.600 2.600M2.800 6h6.800a3.600 3.600 0 0 1 0 7.200H6.400"/>"#
        ),
    ),
    // Two arrows chasing each other round: pull, then push.
    (
        "sync",
        icon_svg!(
            r#"<path d="M13 8a5 5 0 0 1-8.600 3.500M3 8a5 5 0 0 1 8.600-3.500M11.600 2v2.500H9.100M4.400 14v-2.500h2.500"/>"#
        ),
    ),
    (
        "upload",
        icon_svg!(
            r#"<path d="M8 10.500V2.800M4.800 6 8 2.800 11.200 6M2.800 10.500v1.700c0 .6.5 1 1 1h8.400c.5 0 1-.4 1-1v-1.700"/>"#
        ),
    ),
];

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let name = path
            .strip_prefix("icons/")
            .and_then(|p| p.strip_suffix(".svg"));
        Ok(name.and_then(|name| {
            ICONS
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, body)| Cow::Borrowed(body.as_bytes()))
        }))
    }

    fn list(&self, _path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .map(|(n, _)| format!("icons/{n}.svg").into())
            .collect())
    }
}

/// A square icon tinted with `color`.
pub fn icon(name: &'static str, size: Pixels, color: impl Into<Hsla>) -> Svg {
    svg()
        .path(format!("icons/{name}.svg"))
        .size(size)
        .flex_none()
        .text_color(color.into())
}

/// The app icon, for drawing inside the app.
pub fn logo() -> std::sync::Arc<gpui::Image> {
    static LOGO: std::sync::OnceLock<std::sync::Arc<gpui::Image>> = std::sync::OnceLock::new();
    LOGO.get_or_init(|| {
        let bytes = include_bytes!("../assets/icon.png").to_vec();
        std::sync::Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes))
    })
    .clone()
}
