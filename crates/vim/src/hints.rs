//! Visible terminal targets. Positions are inclusive lead cells, like selections.
use crate::{GridPos, LineId, TextSource, row_content_len};
use regex::Regex;
use std::ops::RangeInclusive;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HintMatch {
    pub label: String,
    pub start: GridPos,
    pub end: GridPos,
    pub text: String,
    pub kind: HintKind,
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum HintKind {
    Url,
    Path,
    GitSha,
    /// Matched by a user-configured custom hint rule at the given rule index.
    Custom(usize),
}

#[derive(Clone, Debug)]
pub struct HintRule {
    pub name: String,
    pub regex: Regex,
}

impl HintRule {
    pub fn new(name: impl Into<String>, pattern: &str) -> Result<Self, regex::Error> {
        Ok(Self {
            name: name.into(),
            regex: Regex::new(pattern)?,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct HintOptions<'a> {
    pub alphabet: &'a str,
    pub custom_rules: &'a [HintRule],
}

impl Default for HintOptions<'_> {
    fn default() -> Self {
        Self {
            alphabet: DEFAULT_ALPHABET,
            custom_rules: &[],
        }
    }
}

const DEFAULT_ALPHABET: &str = "asdfghjklqwertyuiopz";

fn classify(text: &str) -> Option<HintKind> {
    if let Some((scheme, rest)) = text.split_once("://") {
        return ((scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
            && !rest.is_empty()
            && !rest.starts_with('/'))
        .then_some(HintKind::Url);
    }
    if (7..=40).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(HintKind::GitSha);
    }
    let mut path = text;
    for _ in 0..2 {
        if let Some((base, n)) = path.rsplit_once(':')
            && !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
        {
            path = base;
        } else {
            break;
        }
    }
    let path = if path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic()
    {
        &path[2..]
    } else {
        path
    };
    if path.contains([':', '=', '|']) || !path.chars().any(|c| c.is_alphanumeric()) {
        return None;
    }
    let extension = path.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && ext.starts_with(char::is_alphabetic)
            && ext.chars().all(|c| c.is_alphanumeric() || c == '_')
    });
    (path.contains(['/', '\\']) || extension).then_some(HintKind::Path)
}

fn scan_custom(chars: &[(char, GridPos)], rules: &[HintRule], out: &mut Vec<HintMatch>) {
    if rules.is_empty() || chars.is_empty() {
        return;
    }
    let mut text = String::with_capacity(chars.len());
    let mut byte_to_char: Vec<(usize, usize)> = Vec::with_capacity(chars.len());
    for (idx, &(ch, _)) in chars.iter().enumerate() {
        byte_to_char.push((text.len(), idx));
        text.push(ch);
    }
    for (rule_idx, rule) in rules.iter().enumerate() {
        for m in rule.regex.find_iter(&text) {
            if m.is_empty() {
                continue;
            }
            let Ok(start_idx) = byte_to_char.binary_search_by_key(&m.start(), |&(b, _)| b) else {
                continue;
            };
            let end_char_idx = match byte_to_char.binary_search_by_key(&m.end(), |&(b, _)| b) {
                Ok(next) => next.saturating_sub(1),
                Err(next) => next.saturating_sub(1),
            };
            if end_char_idx < start_idx {
                continue;
            }
            let start = chars[start_idx].1;
            let end = chars[end_char_idx].1;
            if overlaps_any(out, start, end) {
                continue;
            }
            out.push(HintMatch {
                label: String::new(),
                start,
                end,
                text: m.as_str().to_string(),
                kind: HintKind::Custom(rule_idx),
            });
        }
    }
}

fn overlaps_any(existing: &[HintMatch], start: GridPos, end: GridPos) -> bool {
    existing.iter().any(|h| !(end < h.start || start > h.end))
}

fn scan(chars: &[(char, GridPos)], rules: &[HintRule], out: &mut Vec<HintMatch>) {
    let start_len = out.len();
    scan_custom(chars, rules, out);
    for hint in builtin_matches(chars) {
        if !overlaps_any(&out[start_len..], hint.start, hint.end) {
            out.push(hint);
        }
    }
    out[start_len..].sort_by_key(|h| h.start);
}

pub(crate) fn builtin_matches(chars: &[(char, GridPos)]) -> impl Iterator<Item = HintMatch> {
    chars
        .split(|(c, _)| {
            c.is_whitespace()
                || matches!(c, '\0' | '"' | '\'' | '<' | '>' | '\x60' | '|' | ',' | ';')
        })
        .filter_map(|token| {
            let first = token
                .iter()
                .position(|(c, _)| !matches!(c, '(' | '[' | '{' | '#'))?;
            let mut token = &token[first..];
            while let Some(&(c, _)) = token.last() {
                let open = match c {
                    ')' => '(',
                    ']' => '[',
                    '}' => '{',
                    '.' | ':' | '!' | '?' => '\0',
                    _ => break,
                };
                if open != '\0' && token.iter().any(|&(ch, _)| ch == open) {
                    break;
                }
                token = &token[..token.len() - 1];
            }
            let text: String = token.iter().map(|(c, _)| c).collect();
            let kind = classify(&text)?;
            Some(HintMatch {
                label: String::new(),
                start: token[0].1,
                end: token[token.len() - 1].1,
                text,
                kind,
            })
        })
}

fn normalize_alphabet(raw: &str) -> Vec<char> {
    let mut keys = Vec::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            let lower = ch.to_ascii_lowercase();
            if !keys.contains(&lower) {
                keys.push(lower);
            }
        }
    }
    if keys.len() < 2 {
        return DEFAULT_ALPHABET.chars().collect();
    }
    keys
}

/// Scan only the requested rows, joining soft wraps and skipping wide spacers.
pub fn find_hints(source: &dyn TextSource, rows: RangeInclusive<LineId>) -> Vec<HintMatch> {
    find_hints_with_options(source, rows, &HintOptions::default())
}

/// Scan only the requested rows with custom regex rules and label alphabet.
pub fn find_hints_with_options(
    source: &dyn TextSource,
    rows: RangeInclusive<LineId>,
    opts: &HintOptions<'_>,
) -> Vec<HintMatch> {
    let Some(bounds) = source.line_bounds() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut chars = Vec::new();
    let last = rows.end().min(bounds.end()).0;
    for row in rows.start().max(bounds.start()).0..=last {
        let line = LineId(row);
        for col in 0..row_content_len(source, line) {
            let pos = GridPos::new(line, col);
            if let Some(cell) = source.cell(pos)
                && !cell.is_spacer()
            {
                chars.push((cell.ch, pos));
            }
        }
        if row == last || !source.is_wrapped(line) {
            scan(&chars, opts.custom_rules, &mut out);
            chars.clear();
        }
    }
    let keys = normalize_alphabet(opts.alphabet);
    // Uniform width keeps every label prefix-free, even on very dense screens.
    let mut capacity = keys.len();
    while capacity < out.len() {
        capacity = capacity.saturating_mul(keys.len());
    }
    for (index, hint) in out.iter_mut().enumerate() {
        let mut divisor = capacity;
        while divisor >= keys.len() {
            divisor /= keys.len();
            hint.label.push(keys[index / divisor % keys.len()]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{FakeTextSource, gp};
    #[test]
    fn targets_and_boundaries() {
        let src = FakeTextSource::from_lines(
            120,
            &[
                "(https://example.org/a?x=1&b=2), crates/ui/src/main.rs:42:3 DEAdbee",
                r"C:\src\lib.rs:3 /var/log/a ~/src .\a main.rs:2 http://host",
            ],
        );
        let hints = find_hints(&src, LineId(0)..=LineId(9));
        assert_eq!(
            hints.iter().map(|h| h.text.as_str()).collect::<Vec<_>>(),
            [
                "https://example.org/a?x=1&b=2",
                "crates/ui/src/main.rs:42:3",
                "DEAdbee",
                r"C:\src\lib.rs:3",
                "/var/log/a",
                "~/src",
                r".\a",
                "main.rs:2",
                "http://host"
            ]
        );
        assert_eq!(hints[0].kind, HintKind::Url);
        assert_eq!(hints[1].kind, HintKind::Path);
        assert_eq!(hints[2].kind, HintKind::GitSha);
        assert_eq!(
            hints.iter().map(|h| h.label.as_str()).collect::<String>(),
            "asdfghjkl"
        );
    }
    #[test]
    fn visible_wrapped_positions() {
        let src = FakeTextSource::from_lines(10, &["badcafe", "界 https://abc.de", "abcdef0"]);
        let hints = find_hints(&src, LineId(1)..=LineId(2));
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].start, gp(1, 3));
        assert_eq!(hints[0].end, gp(2, 6));
        assert_eq!(hints[0].text, "https://abc.de");
    }
    #[test]
    fn hashes_and_noise() {
        let src = FakeTextSource::from_lines(
            200,
            &[&format!(
                "abcdef xabcdef0 123.45 / https:// {} {}",
                "a".repeat(40),
                "b".repeat(41)
            )],
        );
        let hints = find_hints(&src, LineId(0)..=LineId(0));
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].text, "a".repeat(40));
    }
    #[test]
    fn unique_labels() {
        for (count, width) in [(20, 1), (21, 2), (400, 2), (401, 3)] {
            let src = FakeTextSource::from_lines(12, &vec!["abcdef0"; count]);
            let hints = find_hints(&src, LineId(0)..=LineId(500));
            assert!(hints.iter().all(|h| h.label.len() == width));
            assert_eq!(
                hints
                    .iter()
                    .map(|h| &h.label)
                    .collect::<std::collections::HashSet<_>>()
                    .len(),
                count
            );
        }
    }

    #[test]
    fn custom_rules_and_alphabet() {
        let rules = vec![
            HintRule::new("jira", r"[A-Z]{2,}-\d+").unwrap(),
            HintRule::new("ipv4", r"\b(?:\d{1,3}\.){3}\d{1,3}\b").unwrap(),
        ];
        let src =
            FakeTextSource::from_lines(100, &["Fix VIM-42 on 10.0.0.12 see https://example.com"]);
        let opts = HintOptions {
            alphabet: "hjkl",
            custom_rules: &rules,
        };
        let hints = find_hints_with_options(&src, LineId(0)..=LineId(0), &opts);
        assert_eq!(
            hints.iter().map(|h| h.text.as_str()).collect::<Vec<_>>(),
            ["VIM-42", "10.0.0.12", "https://example.com"]
        );
        assert_eq!(hints[0].kind, HintKind::Custom(0));
        assert_eq!(hints[1].kind, HintKind::Custom(1));
        assert_eq!(hints[2].kind, HintKind::Url);
        assert_eq!(
            hints.iter().map(|h| h.label.as_str()).collect::<Vec<_>>(),
            ["h", "j", "k"]
        );
    }
}
