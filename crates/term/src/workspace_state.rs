//! Portable workspace layouts. Sessions contain no PTY handles or processes.
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WorkspaceSnapshot {
    pub version: u32,
    pub active_tab: usize,
    pub tabs: Vec<SavedTab>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SavedTab {
    pub title: String,
    pub layout: SavedLayoutNode,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum SavedLayoutNode {
    Pane {
        cwd: Option<String>,
        focused: bool,
    },
    Split {
        axis: SavedSplitAxis,
        children: Vec<(f32, SavedLayoutNode)>,
    },
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum SavedSplitAxis {
    Horizontal,
    Vertical,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

impl WorkspaceSnapshot {
    pub fn sessions_dir() -> Option<PathBuf> {
        Some(crate::Config::config_path()?.with_file_name("sessions"))
    }
    pub fn session_path(name: &str) -> Option<PathBuf> {
        let name: String = name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            .collect();
        if !valid_name(&name) {
            return None;
        }
        Some(Self::sessions_dir()?.join(format!("{name}.toml")))
    }
    pub fn to_toml(&self) -> Result<String, String> {
        toml::to_string_pretty(self).map_err(|e| e.to_string())
    }
    pub fn from_toml(s: &str) -> Result<Self, String> {
        toml::from_str(s).map_err(|e| e.to_string())
    }
    fn path(name: &str) -> Result<PathBuf, String> {
        Self::session_path(name).ok_or_else(|| {
            format!("Invalid session name {name:?} or unavailable configuration directory")
        })
    }
    pub fn save(&self, name: &str) -> Result<PathBuf, String> {
        let path = Self::path(name)?;
        let data = self.to_toml()?;
        fs::create_dir_all(path.parent().unwrap())
            .and_then(|()| fs::write(&path, data))
            .map_err(|e| format!("Cannot save {}: {e}", path.display()))?;
        Ok(path)
    }
    pub fn load(name: &str) -> Result<Self, String> {
        let path = Self::path(name)?;
        let s = fs::read_to_string(&path)
            .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        Self::from_toml(&s).map_err(|e| format!("Invalid session {}: {e}", path.display()))
    }
    pub fn list() -> Vec<String> {
        let Some(entries) = Self::sessions_dir().and_then(|dir| fs::read_dir(dir).ok()) else {
            return Vec::new();
        };
        let mut names: Vec<_> = entries
            .flatten()
            .filter_map(|entry| {
                if !entry.file_type().ok()?.is_file() {
                    return None;
                }
                let file = entry.file_name();
                let name = file.to_str()?.strip_suffix(".toml")?;
                valid_name(name).then(|| name.to_owned())
            })
            .collect();
        names.sort();
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_round_trip() {
        use SavedLayoutNode::*;
        let pane = Pane {
            cwd: None,
            focused: false,
        };
        let split = Split {
            axis: SavedSplitAxis::Horizontal,
            children: vec![
                (0.3, pane.clone()),
                (
                    0.7,
                    Pane {
                        cwd: Some("C:/work dir".into()),
                        focused: true,
                    },
                ),
            ],
        };
        let snapshot = WorkspaceSnapshot {
            version: 1,
            active_tab: 1,
            tabs: vec![
                SavedTab {
                    title: "first".into(),
                    layout: Pane {
                        cwd: None,
                        focused: true,
                    },
                },
                SavedTab {
                    title: "second".into(),
                    layout: Split {
                        axis: SavedSplitAxis::Vertical,
                        children: vec![(1., pane), (1., split)],
                    },
                },
            ],
        };
        assert_eq!(
            WorkspaceSnapshot::from_toml(&snapshot.to_toml().unwrap()).unwrap(),
            snapshot
        );
        assert!(WorkspaceSnapshot::from_toml("bad").is_err());
        let name = format!("test-{}", crate::shell::generate_nonce());
        let path = snapshot.save(&name).unwrap();
        let loaded = WorkspaceSnapshot::load(&name);
        let listed = WorkspaceSnapshot::list();
        fs::remove_file(path).unwrap();
        assert_eq!(loaded.unwrap(), snapshot);
        assert!(listed.contains(&name));
        assert!(WorkspaceSnapshot::load(&name).is_err());
    }
    #[test]
    fn sanitized_paths() {
        for name in ["", "..", "/./", "!!!"] {
            assert!(WorkspaceSnapshot::session_path(name).is_none());
        }
        let dir = WorkspaceSnapshot::sessions_dir().unwrap();
        assert_eq!(
            WorkspaceSnapshot::session_path(r"../../a\\b:C_0-x").unwrap(),
            dir.join("abC_0-x.toml")
        );
    }
}
