//! The agent view's look: flat plates of brushed metal with crisp edges,
//! worked out from whichever theme is active so they sit well on dark and
//! light ones. No drop shadows and no glossy top-to-bottom shading: the
//! metal comes from a fine grain, a soft band of light across each plate
//! and a machined edge.

use gpui::{
    canvas, fill, linear_color_stop, linear_gradient, point, size, Bounds, Corners,
    IntoElement, Pixels, Rgba, Styled, Window,
};

use crate::scale::px;
use crate::theme;

/// The widest a conversation runs before it is centered with room around it.
pub const CONTENT_WIDTH: f32 = 780.;
pub const TEXT_SIZE: f32 = 13.5;
pub const SMALL_TEXT: f32 = 12.;
pub const CODE_TEXT: f32 = 12.;
/// Corners of cards and plates: small, so they read as machined.
pub const RADIUS: f32 = 5.;
/// Corners of the box messages are typed in.
pub const COMPOSER_RADIUS: f32 = 6.;
/// Corners of buttons.
pub const BUTTON_RADIUS: f32 = 4.;

const WHITE: Rgba = Rgba {
    r: 1.,
    g: 1.,
    b: 1.,
    a: 1.,
};
const BLACK: Rgba = Rgba {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 1.,
};

/// `a` moved toward `b` by `amount`, from 0 (all `a`) to 1 (all `b`).
pub fn mix(a: Rgba, b: Rgba, amount: f32) -> Rgba {
    let t = amount.clamp(0., 1.);
    Rgba {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

pub fn alpha(color: Rgba, a: f32) -> Rgba {
    Rgba { a, ..color }
}

fn luminance(color: Rgba) -> f32 {
    0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b
}

/// `color` with `amount` of its color taken out, toward the gray of the
/// same lightness: metal keeps a theme's tone without its tint.
fn desaturate(color: Rgba, amount: f32) -> Rgba {
    let gray = luminance(color);
    mix(
        color,
        Rgba {
            r: gray,
            g: gray,
            b: gray,
            a: color.a,
        },
        amount,
    )
}

/// Whether the active theme is a dark one.
pub fn is_dark() -> bool {
    luminance(theme::bg_app()) < 0.5
}

/// A plate of metal: cards, the box messages are typed in, buttons.
pub fn surface() -> Rgba {
    if is_dark() {
        desaturate(mix(theme::bg_app(), theme::bg_active(), 0.5), 0.45)
    } else {
        desaturate(mix(theme::bg_app(), theme::bg_active(), 0.7), 0.6)
    }
}

/// The inside of a card, below its plate: flat and quiet.
pub fn inset() -> Rgba {
    if is_dark() {
        mix(theme::bg_app(), surface(), 0.35)
    } else {
        desaturate(mix(theme::bg_app(), surface(), 0.3), 0.35)
    }
}

/// The edge of a plate or card.
pub fn edge() -> Rgba {
    let edge = mix(theme::border(), theme::border_strong(), 0.6);
    desaturate(edge, 0.5)
}

/// How bright a color looks, from 0 to 1, as contrast is measured.
fn relative_luminance(color: Rgba) -> f32 {
    let linear = |channel: f32| {
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}

/// Text on an accent-colored button: black on a pale accent, white on a
/// deep one.
pub fn on_accent() -> Rgba {
    on(theme::accent())
}

/// The light themes' accents are deep (about 0.1 to 0.24) and read best
/// with white on them, though the usual contrast formula prefers black;
/// most dark themes' are pale (0.33 and up) and want black. The Owlet
/// family's purple is deep (about 0.18) and takes white.
fn on(background: Rgba) -> Rgba {
    if relative_luminance(background) > 0.3 {
        BLACK
    } else {
        WHITE
    }
}

/// The tint behind an added line, and the mark beside it.
pub fn added_bg() -> Rgba {
    theme::diff_added_bg()
}

pub fn removed_bg() -> Rgba {
    theme::diff_removed_bg()
}

/// The finish of a plate, drawn behind its contents: a soft band of light
/// a third of the way across, fine streaks along it, and a light top edge
/// over a darker bottom one. It must be the plate's first child, and the
/// plate positioned `relative`; `corners` are the plate's.
pub fn brushed(corners: Corners<Pixels>) -> impl IntoElement {
    let dark = is_dark();
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| paint_brushed(bounds, corners, dark, window),
    )
    .absolute()
    .inset_0()
}

/// [`brushed`] for a plate rounded the same at every corner.
pub fn brushed_all(radius: f32) -> impl IntoElement {
    brushed(Corners::all(px(radius)))
}

/// [`brushed`] for a strip across the top of a card.
pub fn brushed_top(radius: f32) -> impl IntoElement {
    brushed(Corners {
        top_left: px(radius),
        top_right: px(radius),
        ..Corners::default()
    })
}

/// A cheap, repeatable stream of numbers, so a plate's grain stays put from
/// one frame to the next.
fn next(seed: &mut u32) -> u32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    *seed
}

fn unit(seed: &mut u32) -> f32 {
    (next(seed) % 10_000) as f32 / 10_000.
}

fn paint_brushed(bounds: Bounds<Pixels>, corners: Corners<Pixels>, dark: bool, window: &mut Window) {
    // Everything here is measured from the plate as drawn, at the scale already.
    use gpui::px;
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    if width < 8. || height < 4. {
        return;
    }
    let (left, top) = (bounds.left(), bounds.top());

    // The band of light, rising to a third of the way across and falling
    // away after.
    let light = if dark {
        alpha(WHITE, 0.035)
    } else {
        alpha(WHITE, 0.5)
    };
    let clear = alpha(light, 0.);
    let peak = (width * 0.32).round();
    let rising = Bounds::new(bounds.origin, size(px(peak), bounds.size.height));
    let falling = Bounds::new(
        point(left + px(peak), top),
        size(px(width - peak), bounds.size.height),
    );
    window.paint_quad(
        fill(
            rising,
            linear_gradient(90., linear_color_stop(clear, 0.), linear_color_stop(light, 1.)),
        )
        .corner_radii(Corners {
            top_left: corners.top_left,
            bottom_left: corners.bottom_left,
            ..Corners::default()
        }),
    );
    window.paint_quad(
        fill(
            falling,
            linear_gradient(90., linear_color_stop(light, 0.), linear_color_stop(clear, 1.)),
        )
        .corner_radii(Corners {
            top_right: corners.top_right,
            bottom_right: corners.bottom_right,
            ..Corners::default()
        }),
    );

    // The grain: hairlines along the plate, some lighter and some darker,
    // of different lengths, one device pixel high.
    let hair = 1. / window.scale_factor().max(1.);
    let margin = f32::from(corners.top_left.max(corners.top_right)).max(2.);
    let usable = width - margin * 2.;
    let mut seed = (width as u32).wrapping_mul(2_654_435_761) ^ (height as u32).wrapping_mul(40_503) | 1;
    let rows = (height / hair) as usize;
    for row in 1..rows.saturating_sub(1) {
        if next(&mut seed) % 3 == 0 {
            continue;
        }
        let length = usable * (0.18 + 0.7 * unit(&mut seed));
        let start = (usable - length) * unit(&mut seed);
        let strength = unit(&mut seed);
        let streak = if next(&mut seed) % 2 == 0 {
            if dark {
                alpha(WHITE, 0.008 + 0.022 * strength)
            } else {
                alpha(WHITE, 0.2 + 0.3 * strength)
            }
        } else if dark {
            alpha(BLACK, 0.04 + 0.08 * strength)
        } else {
            alpha(BLACK, 0.01 + 0.024 * strength)
        };
        window.paint_quad(fill(
            Bounds::new(
                point(left + px(margin + start), top + px(row as f32 * hair)),
                size(px(length), px(hair)),
            ),
            streak,
        ));
    }

    // The machined edge: light along the top, a shade along the bottom.
    let (top_edge, bottom_edge) = if dark {
        (alpha(WHITE, 0.07), alpha(BLACK, 0.3))
    } else {
        (alpha(WHITE, 0.95), alpha(BLACK, 0.05))
    };
    let top_margin = f32::from(corners.top_left.max(corners.top_right));
    window.paint_quad(fill(
        Bounds::new(
            point(left + px(top_margin), top),
            size(px(width - top_margin * 2.), px(hair)),
        ),
        top_edge,
    ));
    let bottom_margin = f32::from(corners.bottom_left.max(corners.bottom_right));
    window.paint_quad(fill(
        Bounds::new(
            point(left + px(bottom_margin), top + px(height - hair)),
            size(px(width - bottom_margin * 2.), px(hair)),
        ),
        bottom_edge,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixing_runs_from_one_color_to_the_other() {
        let red = Rgba {
            r: 1.,
            g: 0.,
            b: 0.,
            a: 1.,
        };
        assert_eq!(mix(red, BLACK, 0.), red);
        assert_eq!(mix(red, BLACK, 1.), BLACK);
        assert_eq!(mix(red, BLACK, 0.5).r, 0.5);
        assert_eq!(mix(red, BLACK, 7.), BLACK);
    }

    #[test]
    fn taking_out_color_keeps_the_lightness() {
        let cream = Rgba {
            r: 0.99,
            g: 0.96,
            b: 0.89,
            a: 1.,
        };
        let gray = desaturate(cream, 1.);
        assert!((gray.r - gray.b).abs() < 1e-6);
        assert!((luminance(gray) - luminance(cream)).abs() < 1e-3);
    }

    #[test]
    fn button_text_stands_out_from_the_button() {
        let hex = |value: u32| Rgba {
            r: ((value >> 16) & 0xff) as f32 / 255.,
            g: ((value >> 8) & 0xff) as f32 / 255.,
            b: (value & 0xff) as f32 / 255.,
            a: 1.,
        };
        // Every light theme's accent takes white, as does Owlet's purple;
        // the other dark themes' take black.
        for deep in [
            0x268bd2, 0x0969da, 0x1e66f5, 0x8662cf, 0xb5532e, 0x3b5bdb, 0xd22d2d, 0x1f7a7a, 0x2f6e5a,
            0x7048c8,
        ] {
            assert_eq!(on(hex(deep)), WHITE, "{deep:06x}");
        }
        for pale in [
            0x6ea8fe, 0x7aa2f7, 0x89b4fa, 0x83a598, 0x88c0d0, 0x82aaff, 0xbd93f9, 0x61afef, 0x9aa8ff,
            0xc6f36b, 0xf47a4a, 0xf2b35b, 0x86d0b0, 0x62d0d6, 0xf2a0c4, 0xa3b8cc,
        ] {
            assert_eq!(on(hex(pale)), BLACK, "{pale:06x}");
        }
    }

    #[test]
    fn the_grain_is_the_same_every_frame() {
        let (mut a, mut b) = (7u32, 7u32);
        let first: Vec<u32> = (0..5).map(|_| next(&mut a)).collect();
        let second: Vec<u32> = (0..5).map(|_| next(&mut b)).collect();
        assert_eq!(first, second);
        assert!(first.iter().all(|&n| n != 0));
    }
}
