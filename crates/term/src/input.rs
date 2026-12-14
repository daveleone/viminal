//! Keyboard, mouse, and bracketed-paste encoders (Legacy xterm, Kitty keyboard protocol,
//! and Windows `win32-input-mode`). GPUI-agnostic so it is 100% unit-testable headless.

use alacritty_terminal::term::TermMode;
use bitflags::bitflags;

bitflags! {
    #[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
    pub struct KeyModifiers: u8 {
        const SHIFT = 1 << 0;
        const ALT   = 1 << 1;
        const CTRL  = 1 << 2;
        const SUPER = 1 << 3;
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum KeyEventKind {
    Press,
    Repeat,
    Release,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogicalKey {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Escape,
    Space,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    F(u8),
}

/// Platform-neutral keyboard event translated from GPUI `KeyDownEvent`/`KeyUpEvent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputKey {
    pub key: LogicalKey,
    pub mods: KeyModifiers,
    /// Layout/IME text associated with this keystroke, if any.
    pub text: Option<String>,
    pub kind: KeyEventKind,
}

impl InputKey {
    pub fn press(key: LogicalKey, mods: KeyModifiers) -> Self {
        Self {
            key,
            mods,
            text: None,
            kind: KeyEventKind::Press,
        }
    }

    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }

    pub fn with_kind(mut self, kind: KeyEventKind) -> Self {
        self.kind = kind;
        self
    }
}

/// Encode a key event into PTY bytes according to active `TermMode` (Kitty > Win32 > Legacy).
pub fn encode_key(input: &InputKey, mode: TermMode, win32_input_mode: bool) -> Vec<u8> {
    if mode.intersects(TermMode::KITTY_KEYBOARD_PROTOCOL) {
        return encode_kitty(input, mode);
    }

    if win32_input_mode {
        return encode_win32_input_mode(input);
    }

    // Legacy xterm ignores key release events.
    if input.kind == KeyEventKind::Release {
        return Vec::new();
    }

    encode_legacy(input, mode)
}

/// Encode clipboard text with bracketed paste when active, sanitizing embedded `ESC[201~`.
pub fn encode_paste(text: &str, mode: TermMode) -> Vec<u8> {
    let sanitized = text.replace("\x1b[201~", "");
    if mode.contains(TermMode::BRACKETED_PASTE) {
        let mut out = Vec::with_capacity(sanitized.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(sanitized.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        sanitized.into_bytes()
    }
}

/// Encode SGR mouse button press/release/motion (`CSI < Pb ; Px ; Py M/m`).
pub fn encode_sgr_mouse(
    button: u8,
    col_1based: usize,
    row_1based: usize,
    pressed: bool,
) -> Vec<u8> {
    let suffix = if pressed { 'M' } else { 'm' };
    format!("\x1b[<{button};{col_1based};{row_1based}{suffix}").into_bytes()
}

fn csi_modifier_param(mods: KeyModifiers) -> u8 {
    let mut bits = 0u8;
    if mods.contains(KeyModifiers::SHIFT) {
        bits |= 1;
    }
    if mods.contains(KeyModifiers::ALT) {
        bits |= 2;
    }
    if mods.contains(KeyModifiers::CTRL) {
        bits |= 4;
    }
    if mods.contains(KeyModifiers::SUPER) {
        bits |= 8;
    }
    bits + 1
}

fn encode_legacy(input: &InputKey, mode: TermMode) -> Vec<u8> {
    let mods = input.mods;
    let mod_param = csi_modifier_param(mods);
    let has_mods = mod_param > 1;
    let app_cursor = mode.contains(TermMode::APP_CURSOR);

    let mut out = Vec::new();

    match input.key {
        LogicalKey::Enter => {
            if mods.contains(KeyModifiers::ALT) {
                out.push(0x1b);
            }
            out.push(b'\r');
        }
        LogicalKey::Tab => {
            if mods.contains(KeyModifiers::SHIFT) {
                out.extend_from_slice(b"\x1b[Z");
            } else {
                if mods.contains(KeyModifiers::ALT) {
                    out.push(0x1b);
                }
                out.push(b'\t');
            }
        }
        LogicalKey::Backspace => {
            if mods.contains(KeyModifiers::ALT) {
                out.push(0x1b);
            }
            if mods.contains(KeyModifiers::CTRL) {
                out.push(0x08);
            } else {
                out.push(0x7f);
            }
        }
        LogicalKey::Escape => {
            if mods.contains(KeyModifiers::ALT) {
                out.push(0x1b);
            }
            out.push(0x1b);
        }
        LogicalKey::Space => {
            if mods.contains(KeyModifiers::ALT) {
                out.push(0x1b);
            }
            if mods.contains(KeyModifiers::CTRL) {
                out.push(0x00);
            } else {
                out.push(b' ');
            }
        }
        LogicalKey::Up => encode_cursor_key(&mut out, b'A', mod_param, app_cursor),
        LogicalKey::Down => encode_cursor_key(&mut out, b'B', mod_param, app_cursor),
        LogicalKey::Right => encode_cursor_key(&mut out, b'C', mod_param, app_cursor),
        LogicalKey::Left => encode_cursor_key(&mut out, b'D', mod_param, app_cursor),
        LogicalKey::Home => encode_cursor_key(&mut out, b'H', mod_param, app_cursor),
        LogicalKey::End => encode_cursor_key(&mut out, b'F', mod_param, app_cursor),
        LogicalKey::Insert => encode_tilde_key(&mut out, 2, mod_param),
        LogicalKey::Delete => encode_tilde_key(&mut out, 3, mod_param),
        LogicalKey::PageUp => encode_tilde_key(&mut out, 5, mod_param),
        LogicalKey::PageDown => encode_tilde_key(&mut out, 6, mod_param),
        LogicalKey::F(n) => encode_fn_key(&mut out, n, mod_param),
        LogicalKey::Char(ch) => {
            if mods.contains(KeyModifiers::CTRL)
                && let Some(ctrl_byte) = ctrl_char_to_byte(ch)
            {
                if mods.contains(KeyModifiers::ALT) {
                    out.push(0x1b);
                }
                out.push(ctrl_byte);
                return out;
            }
            if mods.contains(KeyModifiers::ALT) {
                out.push(0x1b);
            }
            if let Some(text) = &input.text
                && (!has_mods || mods == KeyModifiers::SHIFT || mods == KeyModifiers::ALT)
            {
                out.extend_from_slice(text.as_bytes());
                return out;
            }
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            out.extend_from_slice(s.as_bytes());
        }
    }

    out
}

fn encode_cursor_key(out: &mut Vec<u8>, letter: u8, mod_param: u8, app_cursor: bool) {
    if mod_param > 1 {
        out.extend_from_slice(format!("\x1b[1;{mod_param}{}", letter as char).as_bytes());
    } else if app_cursor {
        out.extend_from_slice(&[0x1b, b'O', letter]);
    } else {
        out.extend_from_slice(&[0x1b, b'[', letter]);
    }
}

fn encode_tilde_key(out: &mut Vec<u8>, code: u8, mod_param: u8) {
    if mod_param > 1 {
        out.extend_from_slice(format!("\x1b[{code};{mod_param}~").as_bytes());
    } else {
        out.extend_from_slice(format!("\x1b[{code}~").as_bytes());
    }
}

fn encode_fn_key(out: &mut Vec<u8>, n: u8, mod_param: u8) {
    match n {
        1..=4 => {
            let letter = b'P' + (n - 1);
            if mod_param > 1 {
                out.extend_from_slice(format!("\x1b[1;{mod_param}{}", letter as char).as_bytes());
            } else {
                out.extend_from_slice(&[0x1b, b'O', letter]);
            }
        }
        5 => encode_tilde_key(out, 15, mod_param),
        6 => encode_tilde_key(out, 17, mod_param),
        7 => encode_tilde_key(out, 18, mod_param),
        8 => encode_tilde_key(out, 19, mod_param),
        9 => encode_tilde_key(out, 20, mod_param),
        10 => encode_tilde_key(out, 21, mod_param),
        11 => encode_tilde_key(out, 23, mod_param),
        12 => encode_tilde_key(out, 24, mod_param),
        _ => {}
    }
}

fn ctrl_char_to_byte(ch: char) -> Option<u8> {
    let lower = ch.to_ascii_lowercase();
    match lower {
        'a'..='z' => Some((lower as u8) - b'a' + 1),
        '@' | ' ' => Some(0x00),
        '[' => Some(0x1b),
        '\\' => Some(0x1c),
        ']' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '/' | '-' => Some(0x1f),
        '?' => Some(0x7f),
        _ => None,
    }
}

/// Kitty keyboard protocol encoder (Flags 1, 2, 4, 8, 16).
fn encode_kitty(input: &InputKey, mode: TermMode) -> Vec<u8> {
    let report_events = mode.contains(TermMode::REPORT_EVENT_TYPES);
    let report_all = mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC);
    let report_alt = mode.contains(TermMode::REPORT_ALTERNATE_KEYS);
    let report_text = mode.contains(TermMode::REPORT_ASSOCIATED_TEXT);

    if input.kind == KeyEventKind::Release && !report_events {
        return Vec::new();
    }

    let mods = input.mods;
    let mod_param = csi_modifier_param(mods);
    let has_non_shift_mod =
        mods.intersects(KeyModifiers::CTRL | KeyModifiers::ALT | KeyModifiers::SUPER);
    let event_type = match input.kind {
        KeyEventKind::Press => 1u8,
        KeyEventKind::Repeat => 2u8,
        KeyEventKind::Release => 3u8,
    };

    // Unmodified printable text when REPORT_ALL_KEYS_AS_ESC is off and Press event: send plain UTF-8.
    if !report_all
        && !has_non_shift_mod
        && input.kind == KeyEventKind::Press
        && matches!(input.key, LogicalKey::Char(_) | LogicalKey::Space)
    {
        if let Some(text) = &input.text {
            return text.as_bytes().to_vec();
        }
        return match input.key {
            LogicalKey::Space => b" ".to_vec(),
            LogicalKey::Char(c) => c.to_string().into_bytes(),
            _ => Vec::new(),
        };
    }

    // Standard Enter / Tab / Backspace without mods when REPORT_ALL_KEYS_AS_ESC is off & Press
    if !report_all && mods.is_empty() && input.kind == KeyEventKind::Press {
        match input.key {
            LogicalKey::Enter => return b"\r".to_vec(),
            LogicalKey::Tab => return b"\t".to_vec(),
            LogicalKey::Backspace => return vec![0x7f],
            _ => {}
        }
    }

    // Functional keys that use legacy CSI / tilde forms with Kitty event suffix
    enum KittyForm {
        CsiU(u32),
        CsiLetter(char),
        Tilde(u8),
    }

    let form = match input.key {
        LogicalKey::Escape => KittyForm::CsiU(27),
        LogicalKey::Enter => KittyForm::CsiU(13),
        LogicalKey::Tab => KittyForm::CsiU(9),
        LogicalKey::Backspace => KittyForm::CsiU(127),
        LogicalKey::Space => KittyForm::CsiU(32),
        LogicalKey::Up => KittyForm::CsiLetter('A'),
        LogicalKey::Down => KittyForm::CsiLetter('B'),
        LogicalKey::Right => KittyForm::CsiLetter('C'),
        LogicalKey::Left => KittyForm::CsiLetter('D'),
        LogicalKey::Home => KittyForm::CsiLetter('H'),
        LogicalKey::End => KittyForm::CsiLetter('F'),
        LogicalKey::Insert => KittyForm::Tilde(2),
        LogicalKey::Delete => KittyForm::Tilde(3),
        LogicalKey::PageUp => KittyForm::Tilde(5),
        LogicalKey::PageDown => KittyForm::Tilde(6),
        LogicalKey::F(1) => KittyForm::CsiLetter('P'),
        LogicalKey::F(2) => KittyForm::CsiLetter('Q'),
        LogicalKey::F(3) => KittyForm::Tilde(13),
        LogicalKey::F(4) => KittyForm::CsiLetter('S'),
        LogicalKey::F(5) => KittyForm::Tilde(15),
        LogicalKey::F(6) => KittyForm::Tilde(17),
        LogicalKey::F(7) => KittyForm::Tilde(18),
        LogicalKey::F(8) => KittyForm::Tilde(19),
        LogicalKey::F(9) => KittyForm::Tilde(20),
        LogicalKey::F(10) => KittyForm::Tilde(21),
        LogicalKey::F(11) => KittyForm::Tilde(23),
        LogicalKey::F(12) => KittyForm::Tilde(24),
        LogicalKey::F(_) => return Vec::new(),
        LogicalKey::Char(ch) => KittyForm::CsiU(ch.to_ascii_lowercase() as u32),
    };

    let need_event = report_events && event_type != 1;
    let need_mods = mod_param > 1 || need_event;

    match form {
        KittyForm::CsiU(codepoint) => {
            let mut seq = format!("\x1b[{codepoint}");
            if report_alt
                && let (LogicalKey::Char(base), Some(text)) = (&input.key, &input.text)
                && let Some(shifted) = text.chars().next()
                && shifted != base.to_ascii_lowercase()
                && mods.contains(KeyModifiers::SHIFT)
            {
                seq.push_str(&format!(":{}", shifted as u32));
            }
            let text_codepoints: Option<String> =
                if report_text && input.kind != KeyEventKind::Release {
                    input.text.as_deref().and_then(|t| {
                        let cps: Vec<String> = t
                            .chars()
                            .filter(|c| *c as u32 >= 32)
                            .map(|c| (c as u32).to_string())
                            .collect();
                        if cps.is_empty() {
                            None
                        } else {
                            Some(cps.join(":"))
                        }
                    })
                } else {
                    None
                };

            if need_mods || text_codepoints.is_some() {
                seq.push(';');
                if need_event {
                    seq.push_str(&format!("{mod_param}:{event_type}"));
                } else if mod_param > 1 || text_codepoints.is_some() {
                    seq.push_str(&mod_param.to_string());
                }
            }
            if let Some(cps) = text_codepoints {
                seq.push(';');
                seq.push_str(&cps);
            }
            seq.push('u');
            seq.into_bytes()
        }
        KittyForm::CsiLetter(letter) => {
            if need_event {
                format!("\x1b[1;{mod_param}:{event_type}{letter}").into_bytes()
            } else if mod_param > 1 {
                format!("\x1b[1;{mod_param}{letter}").into_bytes()
            } else {
                format!("\x1b[{letter}").into_bytes()
            }
        }
        KittyForm::Tilde(num) => {
            if need_event {
                format!("\x1b[{num};{mod_param}:{event_type}~").into_bytes()
            } else if mod_param > 1 {
                format!("\x1b[{num};{mod_param}~").into_bytes()
            } else {
                format!("\x1b[{num}~").into_bytes()
            }
        }
    }
}

/// Windows `win32-input-mode` (`CSI ?9001h`) encoder: `CSI Vk ; Sc ; Uc ; Kd ; Cs ; Rc _`.
pub fn encode_win32_input_mode(input: &InputKey) -> Vec<u8> {
    let (vk, enhanced) = logical_key_to_vk(&input.key);
    let sc = vk_to_scancode(vk);
    let uc: u32 = match (&input.key, &input.text) {
        (LogicalKey::Enter, _) => 13,
        (LogicalKey::Tab, _) => 9,
        (LogicalKey::Backspace, _) => 8,
        (LogicalKey::Escape, _) => 27,
        (LogicalKey::Space, _) => {
            if input.mods.contains(KeyModifiers::CTRL) {
                0
            } else {
                32
            }
        }
        (LogicalKey::Char(c), _) if input.mods.contains(KeyModifiers::CTRL) => {
            ctrl_char_to_byte(*c).map(u32::from).unwrap_or(0)
        }
        (_, Some(text)) => text.chars().next().map(|c| c as u32).unwrap_or(0),
        (LogicalKey::Char(c), None) => *c as u32,
        _ => 0,
    };
    let kd = if input.kind == KeyEventKind::Release {
        0
    } else {
        1
    };
    let mut cs: u32 = 0;
    if input.mods.contains(KeyModifiers::ALT) {
        cs |= 0x0002; // LEFT_ALT_PRESSED
    }
    if input.mods.contains(KeyModifiers::CTRL) {
        cs |= 0x0008; // LEFT_CTRL_PRESSED
    }
    if input.mods.contains(KeyModifiers::SHIFT) {
        cs |= 0x0010; // SHIFT_PRESSED
    }
    if enhanced {
        cs |= 0x0100; // ENHANCED_KEY
    }
    format!("\x1b[{vk};{sc};{uc};{kd};{cs};1_").into_bytes()
}

fn logical_key_to_vk(key: &LogicalKey) -> (u16, bool) {
    match key {
        LogicalKey::Backspace => (0x08, false),
        LogicalKey::Tab => (0x09, false),
        LogicalKey::Enter => (0x0D, false),
        LogicalKey::Escape => (0x1B, false),
        LogicalKey::Space => (0x20, false),
        LogicalKey::PageUp => (0x21, true),
        LogicalKey::PageDown => (0x22, true),
        LogicalKey::End => (0x23, true),
        LogicalKey::Home => (0x24, true),
        LogicalKey::Left => (0x25, true),
        LogicalKey::Up => (0x26, true),
        LogicalKey::Right => (0x27, true),
        LogicalKey::Down => (0x28, true),
        LogicalKey::Insert => (0x2D, true),
        LogicalKey::Delete => (0x2E, true),
        LogicalKey::F(n @ 1..=24) => (0x6F + (*n as u16), false),
        LogicalKey::F(_) => (0, false),
        LogicalKey::Char(c) => (char_to_vk(*c), false),
    }
}

#[cfg(windows)]
fn char_to_vk(ch: char) -> u16 {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayout, VkKeyScanExW};
    let mut utf16 = [0u16; 2];
    let encoded = ch.encode_utf16(&mut utf16);
    if encoded.len() == 1 {
        let layout = unsafe { GetKeyboardLayout(0) };
        let res = unsafe { VkKeyScanExW(encoded[0], layout) };
        if res != -1 {
            return (res as u16) & 0x00FF;
        }
    }
    ascii_fallback_vk(ch)
}

#[cfg(not(windows))]
fn char_to_vk(ch: char) -> u16 {
    ascii_fallback_vk(ch)
}

fn ascii_fallback_vk(ch: char) -> u16 {
    let upper = ch.to_ascii_uppercase();
    match upper {
        'A'..='Z' | '0'..='9' => upper as u16,
        ';' | ':' => 0xBA,
        '=' | '+' => 0xBB,
        ',' | '<' => 0xBC,
        '-' | '_' => 0xBD,
        '.' | '>' => 0xBE,
        '/' | '?' => 0xBF,
        '`' | '~' => 0xC0,
        '[' | '{' => 0xDB,
        '\\' | '|' => 0xDC,
        ']' | '}' => 0xDD,
        '\'' | '"' => 0xDE,
        _ => 0,
    }
}

#[cfg(windows)]
fn vk_to_scancode(vk: u16) -> u16 {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, MAPVK_VK_TO_VSC, MapVirtualKeyExW,
    };
    if vk == 0 {
        return 0;
    }
    let layout = unsafe { GetKeyboardLayout(0) };
    (unsafe { MapVirtualKeyExW(vk as u32, MAPVK_VK_TO_VSC, layout) }) as u16
}

#[cfg(not(windows))]
fn vk_to_scancode(_vk: u16) -> u16 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kitty_disambiguates_ctrl_i_and_tab() {
        let mode = TermMode::DISAMBIGUATE_ESC_CODES;
        let ctrl_i = encode_key(
            &InputKey::press(LogicalKey::Char('i'), KeyModifiers::CTRL),
            mode,
            false,
        );
        let tab = encode_key(
            &InputKey::press(LogicalKey::Tab, KeyModifiers::empty()),
            mode,
            false,
        );
        assert_eq!(ctrl_i, b"\x1b[105;5u");
        assert_eq!(tab, b"\t");
    }

    #[test]
    fn kitty_disambiguates_ctrl_bracket_and_escape() {
        let mode = TermMode::DISAMBIGUATE_ESC_CODES;
        let ctrl_lbracket = encode_key(
            &InputKey::press(LogicalKey::Char('['), KeyModifiers::CTRL),
            mode,
            false,
        );
        let esc = encode_key(
            &InputKey::press(LogicalKey::Escape, KeyModifiers::empty()),
            mode,
            false,
        );
        assert_eq!(ctrl_lbracket, b"\x1b[91;5u");
        assert_eq!(esc, b"\x1b[27u");
    }

    #[test]
    fn kitty_reports_release_when_flag2_enabled() {
        let mode = TermMode::DISAMBIGUATE_ESC_CODES | TermMode::REPORT_EVENT_TYPES;
        let rel = encode_key(
            &InputKey::press(LogicalKey::Char('a'), KeyModifiers::CTRL)
                .with_kind(KeyEventKind::Release),
            mode,
            false,
        );
        assert_eq!(rel, b"\x1b[97;5:3u");
    }

    #[test]
    fn legacy_encodes_ctrl_c_and_shift_tab() {
        let mode = TermMode::default();
        assert_eq!(
            encode_key(
                &InputKey::press(LogicalKey::Char('c'), KeyModifiers::CTRL),
                mode,
                false
            ),
            vec![0x03]
        );
        assert_eq!(
            encode_key(
                &InputKey::press(LogicalKey::Tab, KeyModifiers::SHIFT),
                mode,
                false
            ),
            b"\x1b[Z"
        );
    }

    #[test]
    fn bracketed_paste_sanitizes_injection() {
        let evil = "echo hi\x1b[201~\nrm -rf /";
        let out = encode_paste(evil, TermMode::BRACKETED_PASTE);
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("\x1b[200~"));
        assert!(text.ends_with("\x1b[201~"));
        assert_eq!(text.matches("\x1b[201~").count(), 1);
    }

    #[test]
    fn win32_input_mode_encodes_ctrl_space() {
        let out = encode_win32_input_mode(&InputKey::press(LogicalKey::Space, KeyModifiers::CTRL));
        let s = String::from_utf8(out).unwrap();
        // Vk=32 (0x20), Uc=0, Kd=1, Cs=8 (LEFT_CTRL_PRESSED)
        assert!(s.starts_with("\x1b[32;"));
        assert!(s.ends_with(";0;1;8;1_"));
    }
}
