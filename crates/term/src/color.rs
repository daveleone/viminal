//! Color palette resolution (ANSI 16, xterm 256-color cube/grayscale, 24-bit truecolor).

use alacritty_terminal::term::color::Colors as TermColors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};

/// Packed RGBA8 color independent of GPUI so `term` stays headless.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl RgbColor {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn from_hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xFF) as u8,
            g: ((hex >> 8) & 0xFF) as u8,
            b: (hex & 0xFF) as u8,
            a: 255,
        }
    }

    fn luminance(self) -> f64 {
        static LINEAR: std::sync::LazyLock<[f64; 256]> = std::sync::LazyLock::new(|| {
            std::array::from_fn(|i| {
                let x = i as f64 / 255.0;
                if x <= 0.04045 {
                    x / 12.92
                } else {
                    ((x + 0.055) / 1.055).powf(2.4)
                }
            })
        });
        0.2126 * LINEAR[self.r as usize]
            + 0.7152 * LINEAR[self.g as usize]
            + 0.0722 * LINEAR[self.b as usize]
    }

    /// WCAG contrast of two sRGB colors, ignoring alpha.
    pub fn contrast_ratio(self, other: RgbColor) -> f32 {
        let a = self.luminance() + 0.05;
        let b = other.luminance() + 0.05;
        (a.max(b) / a.min(b)) as f32
    }

    /// Use the nearest passing blend toward the stronger endpoint, or that
    /// endpoint itself when the requested contrast is unattainable.
    pub fn ensure_min_contrast(self, bg: RgbColor, min_ratio: f32) -> RgbColor {
        if min_ratio <= 1.0 || self.contrast_ratio(bg) >= min_ratio {
            return self;
        }
        let target = if Self::rgb(255, 255, 255).contrast_ratio(bg)
            > Self::rgb(0, 0, 0).contrast_ratio(bg)
        {
            255u32
        } else {
            0
        };
        let blend = |amount: u32| {
            let channel =
                |x: u8| ((u32::from(x) * (255 - amount) + target * amount + 127) / 255) as u8;
            Self::rgba(channel(self.r), channel(self.g), channel(self.b), self.a)
        };
        let (mut low, mut high) = (0, 255);
        while low + 1 < high {
            let mid = (low + high) / 2;
            if blend(mid).contrast_ratio(bg) >= min_ratio {
                high = mid;
            } else {
                low = mid;
            }
        }
        blend(high)
    }

    pub fn dim(self) -> Self {
        Self {
            r: ((self.r as u16 * 2) / 3) as u8,
            g: ((self.g as u16 * 2) / 3) as u8,
            b: ((self.b as u16 * 2) / 3) as u8,
            a: self.a,
        }
    }

    pub fn to_u32_rgb(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }
}

/// Default terminal theme palette (Tokyo Night-inspired high-contrast dark).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    pub foreground: RgbColor,
    pub background: RgbColor,
    pub cursor: RgbColor,
    pub selection_bg: RgbColor,
    pub ansi: [RgbColor; 16],
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            foreground: RgbColor::from_hex(0xc0caf5),
            background: RgbColor::from_hex(0x1a1b26),
            cursor: RgbColor::from_hex(0xc0caf5),
            selection_bg: RgbColor::from_hex(0x33467c),
            ansi: [
                // Normal 0..7
                RgbColor::from_hex(0x15161e),
                RgbColor::from_hex(0xf7768e),
                RgbColor::from_hex(0x9ece6a),
                RgbColor::from_hex(0xe0af68),
                RgbColor::from_hex(0x7aa2f7),
                RgbColor::from_hex(0xbb9af7),
                RgbColor::from_hex(0x7dcfff),
                RgbColor::from_hex(0xa9b1d6),
                // Bright 8..15
                RgbColor::from_hex(0x414868),
                RgbColor::from_hex(0xff7a93),
                RgbColor::from_hex(0xb9f27c),
                RgbColor::from_hex(0xff9e64),
                RgbColor::from_hex(0x7da6ff),
                RgbColor::from_hex(0xbb9af7),
                RgbColor::from_hex(0x0db9d7),
                RgbColor::from_hex(0xc0caf5),
            ],
        }
    }
}

impl Palette {
    /// Returns true if the background luminance is light (used by DECSET 2031 theme reporting).
    pub fn is_light(&self) -> bool {
        let bg = self.background;
        let luma = 0.2126 * bg.r as f32 + 0.7152 * bg.g as f32 + 0.0722 * bg.b as f32;
        luma >= 128.0
    }

    pub fn theme_names() -> &'static [&'static str] {
        &[
            "tokyo-night",
            "gruvbox-dark",
            "catppuccin-mocha",
            "nord",
            "light",
        ]
    }

    pub fn by_name(name: &str) -> Option<Self> {
        let (fg, bg, cursor, selection, ansi) = match name {
            "tokyo-night" => return Some(Self::default()),
            "gruvbox-dark" => (
                0xebdbb2,
                0x282828,
                0xfabd2f,
                0x504945,
                [
                    0x282828, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0xa89984,
                    0x928374, 0xfb4934, 0xb8bb26, 0xfabd2f, 0x83a598, 0xd3869b, 0x8ec07c, 0xebdbb2,
                ],
            ),
            "catppuccin-mocha" => (
                0xcdd6f4,
                0x1e1e2e,
                0xf5e0dc,
                0x45475a,
                [
                    0x45475a, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xbac2de,
                    0x585b70, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xa6adc8,
                ],
            ),
            "nord" => (
                0xd8dee9,
                0x2e3440,
                0xd8dee9,
                0x434c5e,
                [
                    0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0,
                    0x4c566a, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4,
                ],
            ),
            "light" => (
                0x24292f,
                0xffffff,
                0x0969da,
                0xb6d7ff,
                [
                    0x24292f, 0xcf222e, 0x116329, 0x9a6700, 0x0969da, 0x8250df, 0x1b7c83, 0x6e7781,
                    0x57606a, 0xa40e26, 0x1a7f37, 0xb35900, 0x0550ae, 0x6639ba, 0x0e6f74, 0x8c959f,
                ],
            ),
            _ => return None,
        };
        Some(Self {
            foreground: RgbColor::from_hex(fg),
            background: RgbColor::from_hex(bg),
            cursor: RgbColor::from_hex(cursor),
            selection_bg: RgbColor::from_hex(selection),
            ansi: ansi.map(RgbColor::from_hex),
        })
    }

    pub fn resolve(
        &self,
        color: Color,
        term_colors: &TermColors,
        bold_as_bright: bool,
    ) -> RgbColor {
        match color {
            Color::Spec(Rgb { r, g, b }) => RgbColor::rgb(r, g, b),
            Color::Indexed(idx) => {
                if let Some(Rgb { r, g, b }) = term_colors[idx as usize] {
                    return RgbColor::rgb(r, g, b);
                }
                self.indexed(idx)
            }
            Color::Named(named) => {
                if let Some(Rgb { r, g, b }) = term_colors[named] {
                    return RgbColor::rgb(r, g, b);
                }
                self.named(named, bold_as_bright)
            }
        }
    }

    fn named(&self, named: NamedColor, bold_as_bright: bool) -> RgbColor {
        let idx = match named {
            NamedColor::Black => Some(0),
            NamedColor::Red => Some(1),
            NamedColor::Green => Some(2),
            NamedColor::Yellow => Some(3),
            NamedColor::Blue => Some(4),
            NamedColor::Magenta => Some(5),
            NamedColor::Cyan => Some(6),
            NamedColor::White => Some(7),
            NamedColor::BrightBlack => Some(8),
            NamedColor::BrightRed => Some(9),
            NamedColor::BrightGreen => Some(10),
            NamedColor::BrightYellow => Some(11),
            NamedColor::BrightBlue => Some(12),
            NamedColor::BrightMagenta => Some(13),
            NamedColor::BrightCyan => Some(14),
            NamedColor::BrightWhite => Some(15),
            NamedColor::DimBlack => return self.ansi[0].dim(),
            NamedColor::DimRed => return self.ansi[1].dim(),
            NamedColor::DimGreen => return self.ansi[2].dim(),
            NamedColor::DimYellow => return self.ansi[3].dim(),
            NamedColor::DimBlue => return self.ansi[4].dim(),
            NamedColor::DimMagenta => return self.ansi[5].dim(),
            NamedColor::DimCyan => return self.ansi[6].dim(),
            NamedColor::DimWhite => return self.ansi[7].dim(),
            NamedColor::Foreground | NamedColor::BrightForeground => return self.foreground,
            NamedColor::DimForeground => return self.foreground.dim(),
            NamedColor::Background => return self.background,
            NamedColor::Cursor => return self.cursor,
        };
        match idx {
            Some(i) if bold_as_bright && i < 8 => self.ansi[i + 8],
            Some(i) => self.ansi[i],
            None => self.foreground,
        }
    }

    fn indexed(&self, idx: u8) -> RgbColor {
        match idx {
            0..=15 => self.ansi[idx as usize],
            16..=231 => {
                let n = idx - 16;
                let r = n / 36;
                let g = (n % 36) / 6;
                let b = n % 6;
                let to_byte = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                RgbColor::rgb(to_byte(r), to_byte(g), to_byte(b))
            }
            232..=255 => {
                let v = 8 + (idx - 232) * 10;
                RgbColor::rgb(v, v, v)
            }
        }
    }
}

#[test]
fn named_palettes_are_distinct() {
    let names = Palette::theme_names();
    for (i, name) in names.iter().enumerate() {
        let palette = Palette::by_name(name).unwrap();
        assert_ne!(palette.foreground, palette.background);
        for prev in &names[..i] {
            assert_ne!(Some(&palette), Palette::by_name(prev).as_ref());
        }
    }
    assert_eq!(Palette::by_name("tokyo-night"), Some(Palette::default()));
    assert!(Palette::by_name("other").is_none());
    assert!(!Palette::by_name("tokyo-night").unwrap().is_light());
    assert!(!Palette::by_name("gruvbox-dark").unwrap().is_light());
    assert!(Palette::by_name("light").unwrap().is_light());
}

#[cfg(test)]
mod tests {
    use super::RgbColor;
    const BLACK: RgbColor = RgbColor::from_hex(0);
    const WHITE: RgbColor = RgbColor::from_hex(0xffffff);

    #[test]
    fn wcag_reference_ratios() {
        assert_eq!(WHITE.contrast_ratio(WHITE), 1.0);
        assert_eq!(BLACK.contrast_ratio(WHITE), 21.0);
        assert!((RgbColor::from_hex(0xff0000).contrast_ratio(BLACK) - 5.252).abs() < 0.001);
    }

    #[test]
    fn contrast_adjustment_preserves_passing_colors() {
        for bg in [BLACK, WHITE] {
            assert_eq!(bg.ensure_min_contrast(bg, 1.0), bg);
            let fg = bg.ensure_min_contrast(bg, 4.5);
            assert!((4.5..4.6).contains(&fg.contrast_ratio(bg)));
            assert_eq!(fg.ensure_min_contrast(bg, 4.5), fg);
        }
        let gray = RgbColor::from_hex(0x888888);
        assert_eq!(gray.ensure_min_contrast(gray, 21.0), BLACK);
    }
}
