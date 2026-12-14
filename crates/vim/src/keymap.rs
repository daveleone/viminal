//! Prefix matching for mode-specific, non-recursive mappings.
use crate::{KeyCode, KeyMod, VimKey};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeymapMatch {
    None,
    Pending,
    Matched(Vec<VimKey>),
}

#[derive(Clone, Debug, Default)]
struct Node {
    edges: HashMap<VimKey, usize>,
    rhs: Option<Vec<VimKey>>,
}

#[derive(Clone, Debug, Default)]
pub struct KeymapTrie {
    nodes: Vec<Node>,
    pending: Vec<VimKey>,
    current: usize,
    longest: Option<(usize, usize)>,
}

fn canonical(mut key: VimKey) -> VimKey {
    if let KeyCode::Char(c) = key.code
        && key.mods.contains(KeyMod::SHIFT)
    {
        key.code = KeyCode::Char(c.to_ascii_uppercase());
        key.mods.remove(KeyMod::SHIFT);
    }
    key
}

impl KeymapTrie {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn clear(&mut self) {
        *self = Self::new();
    }
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
    pub fn pending_keys(&self) -> &[VimKey] {
        &self.pending
    }
    pub fn insert(&mut self, lhs: &[VimKey], rhs: Vec<VimKey>) {
        if lhs.is_empty() {
            return;
        }
        self.reset();
        if self.is_empty() {
            self.nodes.push(Node::default());
        }
        let mut i = 0;
        for &key in lhs {
            let next = self.nodes.len();
            i = *self.nodes[i].edges.entry(canonical(key)).or_insert(next);
            if i == next {
                self.nodes.push(Node::default());
            }
        }
        self.nodes[i].rhs = Some(rhs);
    }
    pub fn from_string_map(map: &BTreeMap<String, String>) -> Result<Self, String> {
        let mut trie = Self::new();
        for (lhs, rhs) in map {
            if lhs.is_empty() {
                return Err("Mapping key cannot be empty".into());
            }
            let parse = |s: &str| {
                VimKey::parse_sequence(s)
                    .map_err(|err| format!("Mapping {lhs:?} -> {rhs:?}: {err}"))
            };
            trie.insert(&parse(lhs)?, parse(rhs)?);
        }
        Ok(trie)
    }
    pub(crate) fn reset(&mut self) {
        self.current = 0;
        self.longest = None;
        self.pending.clear();
    }
    pub(crate) fn accepts(&self, key: VimKey) -> bool {
        self.nodes
            .get(self.current)
            .is_some_and(|node| node.edges.contains_key(&canonical(key)))
    }
    pub fn feed(&mut self, key: VimKey) -> KeymapMatch {
        let Some(&next) = self
            .nodes
            .get(self.current)
            .and_then(|node| node.edges.get(&canonical(key)))
        else {
            if self.pending.is_empty() {
                return KeymapMatch::None;
            }
            let mut keys = self.flush_timeout();
            keys.push(key);
            return KeymapMatch::Matched(keys);
        };
        self.current = next;
        self.pending.push(key);
        if self.nodes[next].rhs.is_some() {
            self.longest = Some((next, self.pending.len()));
        }
        if self.nodes[next].edges.is_empty() {
            KeymapMatch::Matched(self.flush_timeout())
        } else {
            KeymapMatch::Pending
        }
    }
    /// Expand the longest complete mapping and preserve any literal suffix.
    pub fn flush_timeout(&mut self) -> Vec<VimKey> {
        let (mut out, n) = self.longest.map_or_else(
            || (Vec::new(), 0),
            |(i, n)| (self.nodes[i].rhs.clone().unwrap(), n),
        );
        out.extend_from_slice(&self.pending[n..]);
        self.reset();
        out
    }
}
