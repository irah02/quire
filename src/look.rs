//! How Quire looks: near-black (or warm white) surfaces, round corners, and
//! one accent colour the user picks. Every screen takes its colours from
//! [`theme`], so this is the only place that names them.

use ripplet::gpui::{Hsla, Rgba, hsla, rgb};
use ripplet::ui::Theme;

/// The accent colours offered by name: command suffix, name, colour.
pub const ACCENTS: &[(&str, &str, u32)] = &[
    ("green", "Quire Green", 0x0a855a),
    ("red", "Red", 0xe5315c),
    ("orange", "Orange", 0xe8702a),
    ("yellow", "Yellow", 0xf0b429),
    ("teal", "Teal", 0x1ba3ae),
    ("blue", "Blue", 0x3470f5),
    ("violet", "Violet", 0x8a5cf0),
    ("grey", "Grey", 0x7d828c),
];

/// Quire's own green, the accent until another is picked.
pub fn default_accent() -> Hsla {
    rgb(ACCENTS[0].2).into()
}

/// Least contrast for text, and for icons and outlines (WCAG AA).
const TEXT: f32 = 4.5;
const SHAPE: f32 = 3.;

/// The theme for a light or dark window with this accent colour.
pub fn theme(light: bool, accent: Hsla) -> Theme {
    let mut t = if light { Theme::light() } else { Theme::dark() };
    if light {
        t.background = rgb(0xf1f4f2).into();
        t.surface = rgb(0xfdfefd).into();
        t.border = rgb(0xd9dfdc).into();
        t.text = rgb(0x1a201d).into();
        t.muted = rgb(0x5f6964).into();
        t.danger = rgb(0xc02636).into();
    } else {
        t.background = rgb(0x080b0a).into();
        t.surface = rgb(0x141917).into();
        t.border = rgb(0x2a322e).into();
        t.text = rgb(0xf1f5f3).into();
        t.muted = rgb(0x98a49e).into();
        t.danger = rgb(0xff7468).into();
    }
    (t.accent, t.accent_text) = readable(accent, light, t.surface);
    t.focus = t.accent;
    t.density = 0.93;
    t.corners = 1.7;
    t.glossy = true;
    t
}

/// The nearest shade of `accent` that can be seen on `surface` and carries
/// readable text, with the colour of that text.
fn readable(accent: Hsla, light: bool, surface: Hsla) -> (Hsla, Hsla) {
    let (white, ink) = (hsla(0., 0., 1., 1.), hsla(0., 0., 0.05, 1.));
    let shade = |l: f32| Hsla { l: l.clamp(0., 1.), a: 1., ..accent };
    if light {
        // The accent is also text and icons on white, so it has to be dark.
        let mut l = accent.l;
        while l > 0. && contrast(shade(l), white) < TEXT {
            l -= 0.01;
        }
        return (shade(l), white);
    }
    let mut l = accent.l;
    while l < 1. && contrast(shade(l), surface) < SHAPE {
        l += 0.01;
    }
    // White text if a little darkening is enough for it, else dark text.
    let mut darker = l;
    while darker > l - 0.12 && contrast(shade(darker), white) < TEXT {
        darker -= 0.01;
    }
    if contrast(shade(darker), white) >= TEXT && contrast(shade(darker), surface) >= SHAPE {
        (shade(darker), white)
    } else {
        while l < 1. && contrast(shade(l), ink) < TEXT {
            l += 0.01;
        }
        (shade(l), ink)
    }
}

/// The WCAG contrast ratio of two opaque colours, from 1 to 21.
pub fn contrast(a: Hsla, b: Hsla) -> f32 {
    let luminance = |c: Hsla| {
        let Rgba { r, g, b, .. } = c.to_rgb();
        let linear = |x: f32| if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) };
        0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_accent_stays_readable_in_both_themes() {
        let mut colours: Vec<Hsla> = ACCENTS.iter().map(|a| rgb(a.2).into()).collect();
        // Any custom colour, from black to white.
        for h in 0..12 {
            for s in [0., 0.4, 1.] {
                for l in 0..=10 {
                    colours.push(hsla(h as f32 / 12., s, l as f32 / 10., 1.));
                }
            }
        }
        for light in [false, true] {
            for &c in &colours {
                let t = theme(light, c);
                assert!(contrast(t.accent, t.accent_text) >= TEXT - 0.05, "text on {c:?}, light {light}");
                assert!(contrast(t.accent, t.surface) >= SHAPE - 0.05, "{c:?} on a panel, light {light}");
            }
            let t = theme(light, default_accent());
            for (text, on) in
                [(t.text, t.surface), (t.muted, t.surface), (t.muted, t.background), (t.danger, t.surface)]
            {
                assert!(contrast(text, on) >= TEXT, "{text:?} on {on:?}, light {light}");
            }
        }
    }

    #[test]
    fn quires_own_green_is_barely_changed_in_the_dark() {
        let t = theme(false, default_accent());
        assert!((t.accent.l - default_accent().l).abs() < 0.05);
        assert_eq!(t.accent_text, hsla(0., 0., 1., 1.));
    }
}
