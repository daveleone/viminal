//! Platform-neutral key representation and Vim key notation (`<C-w>`, `<CR>`, ...).

use std::fmt;

bitflags::bitflags! {
    /// Modifier keys held during a key press.
    #[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
    pub struct KeyMod: u8 {
        const CTRL = 1;
        const ALT = 1 << 1;
        const SHIFT = 1 << 2;
        const SUPER = 1 << 3;
    }
}

/// A logical key.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum KeyCode {
    /// A character key. Shifted characters arrive already shifted (`'A'`, `'?'`).
    Char(char),
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Space,
    F(u8),
}

/// A key press as seen by the Vim engine.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct VimKey {
    pub code: KeyCode,
    pub mods: KeyMod,
}

/// Error returned by [`VimKey::parse`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyParseError(pub String);

impl fmt::Display for KeyParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid key notation: {}", self.0)
    }
}

impl std::error::Error for KeyParseError {}

impl VimKey {
    #[inline]
    pub const fn new(code: KeyCode, mods: KeyMod) -> Self {
        Self { code, mods }
    }

    /// A key without modifiers.
    #[inline]
    pub const fn plain(code: KeyCode) -> Self {
        Self::new(code, KeyMod::empty())
    }

    /// An unmodified character key.
    #[inline]
    pub const fn char(c: char) -> Self {
        Self::plain(KeyCode::Char(c))
    }

    /// `Ctrl` + character.
    #[inline]
    pub const fn ctrl(c: char) -> Self {
        Self::new(KeyCode::Char(c), KeyMod::CTRL)
    }

    /// Parse a mapping sequence. The Normal/Visual leader is Space.
    pub fn parse_sequence(notation: &str) -> Result<Vec<Self>, KeyParseError> {
        Self::parse(notation)
    }

    /// Parse a sequence in Vim key notation, e.g. `"<C-\\><C-n>2yiw"`.
    ///
    /// Supported: plain characters, `<C-x>`, `<A-x>`/`<M-x>`, `<S-x>`,
    /// `<D-x>` (super), `<CR>`, `<Esc>`, `<Tab>`, `<BS>`, `<Del>`, arrows,
    /// `<Home>`, `<End>`, `<PageUp>`, `<PageDown>`, `<Space>`, `<lt>`,
    /// `<Bslash>`, `<Bar>`, `<F1>`..`<F24>`. A `<` that does not start a valid
    /// token is taken literally.
    pub fn parse(notation: &str) -> Result<Vec<VimKey>, KeyParseError> {
        let chars: Vec<char> = notation.chars().collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if c == '<'
                && let Some(rel) = chars[i + 1..].iter().position(|&ch| ch == '>')
            {
                let token: String = chars[i + 1..i + 1 + rel].iter().collect();
                if !token.is_empty() {
                    if let Some(key) = parse_token(&token) {
                        out.push(key);
                        i += rel + 2;
                        continue;
                    }
                    if token.contains('-') || token.len() > 1 {
                        return Err(KeyParseError(format!("<{token}>")));
                    }
                }
            }
            out.push(if c == ' ' {
                VimKey::plain(KeyCode::Space)
            } else {
                VimKey::char(c)
            });
            i += 1;
        }
        Ok(out)
    }

    /// Vim notation for this key (`"a"`, `"<C-w>"`, `"<CR>"`).
    pub fn notation(&self) -> String {
        let base = match self.code {
            KeyCode::Char('<') => "lt".to_string(),
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter => "CR".into(),
            KeyCode::Escape => "Esc".into(),
            KeyCode::Tab => "Tab".into(),
            KeyCode::Backspace => "BS".into(),
            KeyCode::Delete => "Del".into(),
            KeyCode::Up => "Up".into(),
            KeyCode::Down => "Down".into(),
            KeyCode::Left => "Left".into(),
            KeyCode::Right => "Right".into(),
            KeyCode::Home => "Home".into(),
            KeyCode::End => "End".into(),
            KeyCode::PageUp => "PageUp".into(),
            KeyCode::PageDown => "PageDown".into(),
            KeyCode::Space => "Space".into(),
            KeyCode::F(n) => format!("F{n}"),
        };
        let mut prefix = String::new();
        if self.mods.contains(KeyMod::CTRL) {
            prefix.push_str("C-");
        }
        if self.mods.contains(KeyMod::ALT) {
            prefix.push_str("A-");
        }
        if self.mods.contains(KeyMod::SHIFT) && !matches!(self.code, KeyCode::Char(_)) {
            prefix.push_str("S-");
        }
        if self.mods.contains(KeyMod::SUPER) {
            prefix.push_str("D-");
        }
        let named = !matches!(self.code, KeyCode::Char(c) if c != '<');
        if prefix.is_empty() && !named {
            base
        } else {
            format!("<{prefix}{base}>")
        }
    }

    /// Compact representation for the `showcmd` area (`^W`, `"a`, `2y`).
    pub fn showcmd_repr(&self) -> String {
        match (self.code, self.ctrl_only()) {
            (KeyCode::Char(c), true) => format!("^{}", c.to_ascii_uppercase()),
            (KeyCode::Char(c), false) if self.extra_mods().is_empty() => c.to_string(),
            (KeyCode::Space, false) if self.extra_mods().is_empty() => " ".into(),
            _ => self.notation(),
        }
    }

    /// Modifiers other than SHIFT.
    #[inline]
    fn extra_mods(&self) -> KeyMod {
        self.mods - KeyMod::SHIFT
    }

    #[inline]
    fn ctrl_only(&self) -> bool {
        self.extra_mods() == KeyMod::CTRL
    }

    /// The character typed when no Ctrl/Alt/Super modifier is held.
    pub(crate) fn plain_char(&self) -> Option<char> {
        if !self.extra_mods().is_empty() {
            return None;
        }
        match self.code {
            KeyCode::Char(c) => Some(c),
            KeyCode::Space => Some(' '),
            _ => None,
        }
    }

    /// The (lowercased) character of a `Ctrl`-chord, e.g. `<C-w>` → `'w'`.
    pub(crate) fn ctrl_char(&self) -> Option<char> {
        if !self.ctrl_only() {
            // Raw C0 control characters (some platforms deliver these).
            if self.extra_mods().is_empty()
                && let KeyCode::Char(c) = self.code
                && (c as u32) < 0x20
                && !matches!(c, '\t' | '\r' | '\n' | '\x1b' | '\x08')
            {
                return char::from_u32(c as u32 + 0x60).map(|c| match c {
                    '{' => '[',
                    '|' => '\\',
                    '}' => ']',
                    other => other,
                });
            }
            return None;
        }
        match self.code {
            KeyCode::Char(c) => Some(c.to_ascii_lowercase()),
            KeyCode::Space => Some(' '),
            _ => None,
        }
    }

    /// `<Esc>`, `<C-[>` or `<C-c>`.
    pub(crate) fn is_escape(&self) -> bool {
        (self.code == KeyCode::Escape && self.extra_mods().is_empty())
            || matches!(self.ctrl_char(), Some('[') | Some('c'))
    }

    /// Plain key with no Ctrl/Alt/Super held.
    pub(crate) fn is_plain(&self, code: KeyCode) -> bool {
        self.code == code && self.extra_mods().is_empty()
    }
}

impl fmt::Display for VimKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.notation())
    }
}

fn parse_token(token: &str) -> Option<VimKey> {
    let mut mods = KeyMod::empty();
    let mut rest = token;
    loop {
        let bytes = rest.as_bytes();
        if bytes.len() > 2 && bytes[1] == b'-' {
            let m = match bytes[0].to_ascii_uppercase() {
                b'C' => KeyMod::CTRL,
                b'A' | b'M' => KeyMod::ALT,
                b'S' => KeyMod::SHIFT,
                b'D' => KeyMod::SUPER,
                _ => break,
            };
            mods |= m;
            rest = &rest[2..];
        } else {
            break;
        }
    }
    let lower = rest.to_ascii_lowercase();
    let code = match lower.as_str() {
        "cr" | "enter" | "return" => KeyCode::Enter,
        "esc" => KeyCode::Escape,
        "tab" => KeyCode::Tab,
        "bs" | "backspace" => KeyCode::Backspace,
        "del" | "delete" => KeyCode::Delete,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        "space" | "leader" => KeyCode::Space,
        "lt" => KeyCode::Char('<'),
        "bslash" => KeyCode::Char('\\'),
        "bar" => KeyCode::Char('|'),
        _ => {
            let mut it = rest.chars();
            match (it.next(), it.next()) {
                (Some(c), None) if !mods.is_empty() => {
                    if mods.contains(KeyMod::CTRL) {
                        KeyCode::Char(c.to_ascii_lowercase())
                    } else {
                        KeyCode::Char(c)
                    }
                }
                _ => {
                    let n: u8 = lower.strip_prefix('f')?.parse().ok()?;
                    if !(1..=24).contains(&n) {
                        return None;
                    }
                    KeyCode::F(n)
                }
            }
        }
    };
    Some(VimKey::new(code, mods))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_notation() {
        let keys = VimKey::parse("<C-\\><C-n>2y<lt><CR> <F5>").unwrap();
        assert_eq!(
            keys,
            vec![
                VimKey::ctrl('\\'),
                VimKey::ctrl('n'),
                VimKey::char('2'),
                VimKey::char('y'),
                VimKey::char('<'),
                VimKey::plain(KeyCode::Enter),
                VimKey::plain(KeyCode::Space),
                VimKey::plain(KeyCode::F(5)),
            ]
        );
        assert!(VimKey::parse("<C-Bogus>").is_err());
        assert_eq!(VimKey::parse("<").unwrap(), vec![VimKey::char('<')]);
    }

    #[test]
    fn notation_roundtrip() {
        for s in ["<C-w>", "<CR>", "a", "<lt>", "<A-x>", "<S-Tab>", "<F12>"] {
            let k = VimKey::parse(s).unwrap();
            assert_eq!(k.len(), 1);
            assert_eq!(k[0].notation(), s);
        }
    }

    #[test]
    fn ctrl_detection() {
        assert_eq!(VimKey::ctrl('W').ctrl_char(), Some('w'));
        assert_eq!(VimKey::char('\x17').ctrl_char(), Some('w'));
        assert_eq!(VimKey::char('\x1c').ctrl_char(), Some('\\'));
        assert!(VimKey::ctrl('[').is_escape());
        assert!(VimKey::plain(KeyCode::Escape).is_escape());
        assert_eq!(VimKey::ctrl('w').showcmd_repr(), "^W");
        assert_eq!(
            VimKey::new(KeyCode::Char('A'), KeyMod::SHIFT).plain_char(),
            Some('A')
        );
    }
}
