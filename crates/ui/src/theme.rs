//! Derived modern UI surface tokens computed from the active terminal `Palette`
//! so every built-in theme (including `light`) renders cohesive chrome, borders,
//! overlays, and typography.

use gpui::{Hsla, Rgba};
use term::{Palette, RgbColor};

#[derive(Copy, Clone, Debug)]
pub struct UiTheme {
    /// Outer window chassis behind the sidebar/topbar and inset terminal canvas.
    pub chassis: Hsla,
    /// Primary terminal grid background.
    pub surface: Hsla,
    /// Softly elevated active tab / floating overlay card surface.
    pub surface_elev: Hsla,
    /// Subtle hover fill for inactive tabs and icon buttons.
    pub surface_hover: Hsla,
    /// Recessed inner editor well (Prompt Bridge / Wildmenu input).
    pub surface_well: Hsla,
    /// Quiet bottom statusline strip background.
    pub status_bg: Hsla,
    /// Subtle 1px structural hairline.
    pub border: Hsla,
    /// Slightly stronger border for floating overlays and active items.
    pub border_strong: Hsla,
    /// Focused split rim accent.
    pub border_focus: Hsla,
    /// Primary text color.
    pub fg: Hsla,
    /// Secondary muted metadata color.
    pub fg_muted: Hsla,
    /// Quietest dim captions / indices.
    pub fg_dim: Hsla,
    /// Semantic accents from the active ANSI palette.
    pub accent: Hsla,
    pub green: Hsla,
    pub red: Hsla,
    pub amber: Hsla,
    pub purple: Hsla,
    pub cyan: Hsla,
    /// High-contrast text on solid accent/amber chips.
    pub on_accent: Hsla,
}

impl UiTheme {
    pub fn from_palette(pal: &Palette) -> Self {
        let is_light = pal.is_light();
        let bg = pal.background;
        let fg = pal.foreground;
        let accent = pal.ansi[4];

        let (chassis, surface_elev, surface_hover, surface_well, status_bg) = if is_light {
            (
                mix_rgb(bg, RgbColor::from_hex(0xdce1eb), 0.72),
                RgbColor::from_hex(0xffffff),
                mix_rgb(bg, fg, 0.07),
                mix_rgb(bg, RgbColor::from_hex(0xedf1f7), 0.75),
                mix_rgb(bg, RgbColor::from_hex(0xe8ecf4), 0.55),
            )
        } else {
            (
                mix_rgb(bg, RgbColor::rgb(6, 7, 11), 0.34),
                mix_rgb(bg, fg, 0.085),
                mix_rgb(bg, fg, 0.13),
                mix_rgb(bg, RgbColor::rgb(4, 5, 8), 0.42),
                mix_rgb(bg, RgbColor::rgb(6, 7, 11), 0.22),
            )
        };

        let border_alpha = if is_light { 0.12 } else { 0.085 };
        let border_strong_alpha = if is_light { 0.19 } else { 0.15 };
        let border_rgb = if is_light {
            fg
        } else {
            RgbColor::rgb(255, 255, 255)
        };

        let fg_muted = mix_rgb(fg, bg, if is_light { 0.32 } else { 0.36 });
        let fg_dim = mix_rgb(fg, bg, if is_light { 0.54 } else { 0.58 });
        let border_focus = mix_rgb(accent, bg, 0.48);
        let on_accent = if is_light {
            RgbColor::rgb(255, 255, 255)
        } else {
            RgbColor::from_hex(0x11121a)
        };

        Self {
            chassis: to_hsla(chassis, 1.0),
            surface: to_hsla(bg, 1.0),
            surface_elev: to_hsla(surface_elev, 1.0),
            surface_hover: to_hsla(surface_hover, 1.0),
            surface_well: to_hsla(surface_well, 1.0),
            status_bg: to_hsla(status_bg, 1.0),
            border: to_hsla(border_rgb, border_alpha),
            border_strong: to_hsla(border_rgb, border_strong_alpha),
            border_focus: to_hsla(border_focus, 1.0),
            fg: to_hsla(fg, 1.0),
            fg_muted: to_hsla(fg_muted, 1.0),
            fg_dim: to_hsla(fg_dim, 1.0),
            accent: to_hsla(accent, 1.0),
            green: to_hsla(pal.ansi[2], 1.0),
            red: to_hsla(pal.ansi[1], 1.0),
            amber: to_hsla(pal.ansi[3], 1.0),
            purple: to_hsla(pal.ansi[5], 1.0),
            cyan: to_hsla(pal.ansi[6], 1.0),
            on_accent: to_hsla(on_accent, 1.0),
        }
    }
}

fn mix_rgb(a: RgbColor, b: RgbColor, t: f32) -> RgbColor {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    RgbColor::rgb(
        (a.r as f32 * inv + b.r as f32 * t).round() as u8,
        (a.g as f32 * inv + b.g as f32 * t).round() as u8,
        (a.b as f32 * inv + b.b as f32 * t).round() as u8,
    )
}

pub fn to_hsla(c: RgbColor, alpha: f32) -> Hsla {
    Rgba {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: alpha,
    }
    .into()
}
