//! Translation between `gpui::Keystroke`, `vim::VimKey`, and `term::InputKey`.

use gpui::{KeyDownEvent, KeyUpEvent, Keystroke};
use term::{InputKey, KeyEventKind, KeyModifiers, LogicalKey};
use vim::{KeyCode as VimKeyCode, KeyMod as VimKeyMod, VimKey};

pub fn gpui_mods_to_term(ks: &Keystroke) -> KeyModifiers {
    let mut m = KeyModifiers::empty();
    if ks.modifiers.shift {
        m |= KeyModifiers::SHIFT;
    }
    if ks.modifiers.alt {
        m |= KeyModifiers::ALT;
    }
    if ks.modifiers.control {
        m |= KeyModifiers::CTRL;
    }
    if ks.modifiers.platform {
        m |= KeyModifiers::SUPER;
    }
    m
}

pub fn gpui_mods_to_vim(ks: &Keystroke) -> VimKeyMod {
    let mut m = VimKeyMod::empty();
    if ks.modifiers.shift {
        m |= VimKeyMod::SHIFT;
    }
    if ks.modifiers.alt {
        m |= VimKeyMod::ALT;
    }
    if ks.modifiers.control {
        m |= VimKeyMod::CTRL;
    }
    if ks.modifiers.platform {
        m |= VimKeyMod::SUPER;
    }
    m
}

pub fn keystroke_to_logical(ks: &Keystroke) -> Option<LogicalKey> {
    let k = ks.key.as_str();
    match k {
        "enter" => Some(LogicalKey::Enter),
        "tab" => Some(LogicalKey::Tab),
        "backspace" => Some(LogicalKey::Backspace),
        "escape" => Some(LogicalKey::Escape),
        "space" => Some(LogicalKey::Space),
        "delete" => Some(LogicalKey::Delete),
        "insert" => Some(LogicalKey::Insert),
        "home" => Some(LogicalKey::Home),
        "end" => Some(LogicalKey::End),
        "pageup" => Some(LogicalKey::PageUp),
        "pagedown" => Some(LogicalKey::PageDown),
        "up" => Some(LogicalKey::Up),
        "down" => Some(LogicalKey::Down),
        "left" => Some(LogicalKey::Left),
        "right" => Some(LogicalKey::Right),
        _ if k.starts_with('f') && k.len() >= 2 => {
            if let Ok(n) = k[1..].parse::<u8>()
                && (1..=24).contains(&n)
            {
                return Some(LogicalKey::F(n));
            }
            single_char_key(ks)
        }
        _ => single_char_key(ks),
    }
}

fn single_char_key(ks: &Keystroke) -> Option<LogicalKey> {
    // Prefer `key_char` when no Ctrl/Alt/Super is active so shifted punctuation (`$`, `^`, `?`, `/`)
    // and international characters work accurately.
    let no_cmd_mods = !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform;
    if no_cmd_mods && let Some(kc) = ks.key_char.as_deref() {
        let mut chars = kc.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Some(LogicalKey::Char(c));
        }
    }
    let mut chars = ks.key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Some(LogicalKey::Char(c));
    }
    None
}

pub fn key_down_to_input_key(ev: &KeyDownEvent) -> Option<InputKey> {
    let key = keystroke_to_logical(&ev.keystroke)?;
    let kind = if ev.is_held {
        KeyEventKind::Repeat
    } else {
        KeyEventKind::Press
    };
    let mut input = InputKey::press(key, gpui_mods_to_term(&ev.keystroke)).with_kind(kind);
    if let Some(ref kc) = ev.keystroke.key_char {
        input = input.with_text(kc.clone());
    }
    Some(input)
}

pub fn key_up_to_input_key(ev: &KeyUpEvent) -> Option<InputKey> {
    let key = keystroke_to_logical(&ev.keystroke)?;
    let mut input =
        InputKey::press(key, gpui_mods_to_term(&ev.keystroke)).with_kind(KeyEventKind::Release);
    if let Some(ref kc) = ev.keystroke.key_char {
        input = input.with_text(kc.clone());
    }
    Some(input)
}

pub fn keystroke_to_vim_key(ks: &Keystroke) -> Option<VimKey> {
    let mods = gpui_mods_to_vim(ks);
    let logical = keystroke_to_logical(ks)?;
    let code = match logical {
        LogicalKey::Enter => VimKeyCode::Enter,
        LogicalKey::Tab => VimKeyCode::Tab,
        LogicalKey::Backspace => VimKeyCode::Backspace,
        LogicalKey::Escape => VimKeyCode::Escape,
        LogicalKey::Space => VimKeyCode::Space,
        LogicalKey::Delete => VimKeyCode::Delete,
        LogicalKey::Home => VimKeyCode::Home,
        LogicalKey::End => VimKeyCode::End,
        LogicalKey::PageUp => VimKeyCode::PageUp,
        LogicalKey::PageDown => VimKeyCode::PageDown,
        LogicalKey::Up => VimKeyCode::Up,
        LogicalKey::Down => VimKeyCode::Down,
        LogicalKey::Left => VimKeyCode::Left,
        LogicalKey::Right => VimKeyCode::Right,
        LogicalKey::F(n) => VimKeyCode::F(n),
        LogicalKey::Insert => return None,
        LogicalKey::Char(c) => VimKeyCode::Char(c),
    };
    Some(VimKey { code, mods })
}

/// True when a keystroke in Terminal mode should be encoded directly in `on_key_down`
/// rather than falling through to `EntityInputHandler::replace_text_in_range`.
pub fn should_handle_in_key_down_terminal(ks: &Keystroke) -> bool {
    if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
        return true;
    }
    matches!(
        ks.key.as_str(),
        "enter"
            | "tab"
            | "backspace"
            | "escape"
            | "delete"
            | "insert"
            | "home"
            | "end"
            | "pageup"
            | "pagedown"
            | "up"
            | "down"
            | "left"
            | "right"
    ) || (ks.key.starts_with('f') && ks.key[1..].parse::<u8>().is_ok())
}
