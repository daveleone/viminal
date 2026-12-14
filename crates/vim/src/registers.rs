//! Vim registers: `"` (unnamed), `0` (last yank), `a-z` (`A-Z` append),
//! `+`/`*` (system clipboard) and `_` (black hole).

use std::collections::HashMap;

/// Contents of one register.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RegisterContent {
    pub text: String,
    pub linewise: bool,
}

/// Register store.
#[derive(Clone, Debug, Default)]
pub struct Registers {
    map: HashMap<char, RegisterContent>,
}

impl Registers {
    /// Whether `c` names a register usable after `"`.
    pub fn is_valid_name(c: char) -> bool {
        matches!(c, '"' | '+' | '*' | '_' | '-' | '0'..='9' | 'a'..='z' | 'A'..='Z')
    }

    fn canonical(c: char) -> char {
        c.to_ascii_lowercase()
    }

    /// Read a register (`A-Z` read their lowercase counterpart).
    pub fn get(&self, name: char) -> Option<&RegisterContent> {
        self.map.get(&Self::canonical(name))
    }

    /// Overwrite a register directly (e.g. syncing `+` from the OS clipboard).
    pub fn set(&mut self, name: char, content: RegisterContent) {
        if name != '_' {
            self.map.insert(Self::canonical(name), content);
        }
    }

    /// Record a yank. Returns the register name to report in
    /// [`crate::Effect::Yank`] plus the resulting content, or `None` for the
    /// black-hole register.
    pub fn record_yank(
        &mut self,
        name: Option<char>,
        text: String,
        linewise: bool,
        unnamedplus: bool,
    ) -> Option<(char, RegisterContent)> {
        let content = RegisterContent { text, linewise };
        match name {
            Some('_') => None,
            None | Some('"') => {
                self.map.insert('"', content.clone());
                self.map.insert('0', content.clone());
                if unnamedplus {
                    self.map.insert('+', content.clone());
                    Some(('+', content))
                } else {
                    Some(('"', content))
                }
            }
            Some(c @ 'A'..='Z') => {
                let lower = c.to_ascii_lowercase();
                let merged = match self.map.get(&lower) {
                    Some(prev) => {
                        let mut text = prev.text.clone();
                        let linewise = prev.linewise || content.linewise;
                        if linewise && !text.is_empty() && !text.ends_with('\n') {
                            text.push('\n');
                        }
                        text.push_str(&content.text);
                        if linewise && !text.ends_with('\n') {
                            text.push('\n');
                        }
                        RegisterContent { text, linewise }
                    }
                    None => content,
                };
                self.map.insert(lower, merged.clone());
                self.map.insert('"', merged.clone());
                Some((lower, merged))
            }
            Some(c) => {
                self.map.insert(c, content.clone());
                self.map.insert('"', content.clone());
                Some((c, content))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unnamed_and_zero() {
        let mut r = Registers::default();
        let (name, _) = r.record_yank(None, "abc".into(), false, false).unwrap();
        assert_eq!(name, '"');
        assert_eq!(r.get('0').unwrap().text, "abc");
        assert_eq!(r.get('"').unwrap().text, "abc");
        let (name, _) = r.record_yank(None, "x".into(), false, true).unwrap();
        assert_eq!(name, '+');
        assert_eq!(r.get('+').unwrap().text, "x");
    }

    #[test]
    fn append_uppercase() {
        let mut r = Registers::default();
        r.record_yank(Some('a'), "foo".into(), false, false);
        let (name, c) = r
            .record_yank(Some('A'), "bar".into(), false, false)
            .unwrap();
        assert_eq!(name, 'a');
        assert_eq!(c.text, "foobar");
        r.record_yank(Some('A'), "line\n".into(), true, false);
        let a = r.get('a').unwrap();
        assert!(a.linewise);
        assert_eq!(a.text, "foobar\nline\n");
        // `0` is untouched by named yanks
        assert!(r.get('0').is_none());
    }

    #[test]
    fn black_hole() {
        let mut r = Registers::default();
        assert!(r.record_yank(Some('_'), "x".into(), false, false).is_none());
        assert!(r.get('"').is_none());
    }
}
