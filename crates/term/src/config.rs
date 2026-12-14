//! User preferences shared by the UI and PTY sessions.
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub font: FontConfig,
    pub theme: String,
    pub shell: ShellConfig,
    pub scrollback: ScrollbackConfig,
    pub vim: VimConfig,
    #[serde(default)]
    pub keys: KeysConfig,
    #[serde(default)]
    pub hints: HintsConfig,
    #[serde(default)]
    pub ui: UiConfig,
}

#[derive(Copy, Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TabLayout {
    #[default]
    Sidebar,
    Topbar,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct UiConfig {
    pub min_contrast: f32,
    pub visual_bell: bool,
    pub bell_duration_ms: u64,
    pub tab_layout: TabLayout,
    pub sidebar_width: f32,
    pub show_single_tab: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            min_contrast: 1.0,
            visual_bell: true,
            bell_duration_ms: 120,
            tab_layout: TabLayout::Sidebar,
            sidebar_width: 196.0,
            show_single_tab: true,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct HintsConfig {
    pub alphabet: String,
    pub rules: Vec<HintRuleConfig>,
}

impl Default for HintsConfig {
    fn default() -> Self {
        Self {
            alphabet: "asdfghjklqwertyuiopz".into(),
            rules: Vec::new(),
        }
    }
}

impl HintsConfig {
    pub fn compile_rules(&self) -> Vec<vim::HintRule> {
        self.rules
            .iter()
            .filter_map(|r| vim::HintRule::new(&r.name, &r.pattern).ok())
            .collect()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HintRuleConfig {
    pub name: String,
    pub pattern: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct KeysConfig {
    pub normal: std::collections::BTreeMap<String, String>,
    pub visual: std::collections::BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font: Default::default(),
            theme: "tokyo-night".into(),
            shell: Default::default(),
            scrollback: Default::default(),
            vim: Default::default(),
            keys: Default::default(),
            hints: Default::default(),
            ui: Default::default(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct FontConfig {
    pub family: Option<String>,
    pub size: f32,
    pub line_height: f32,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self {
            family: None,
            size: 14.0,
            line_height: 1.35,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ShellConfig {
    pub program: Option<String>,
    pub args: Vec<String>,
    pub integration: bool,
    pub start_in_normal_mode: bool,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            program: None,
            args: Vec::new(),
            integration: true,
            start_in_normal_mode: true,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ScrollbackConfig {
    pub lines: usize,
}

impl Default for ScrollbackConfig {
    fn default() -> Self {
        Self { lines: 10_000 }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct VimConfig {
    pub timeout_ms: u64,
    pub clipboard_unnamedplus: bool,
}

impl Default for VimConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 1000,
            clipboard_unnamedplus: true,
        }
    }
}

impl Config {
    pub fn config_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(dirs::config_dir)?;
        Some(base.join("viminal").join("viminal.toml"))
    }

    pub fn parse_toml(src: &str) -> Result<Self, String> {
        let cfg: Self = toml::from_str(src).map_err(|err| err.to_string())?;
        if !(1.0..=21.0).contains(&cfg.ui.min_contrast) {
            return Err("ui.min_contrast must be a finite number between 1 and 21".into());
        }
        if !cfg.ui.sidebar_width.is_finite() || !(120.0..=360.0).contains(&cfg.ui.sidebar_width) {
            return Err("ui.sidebar_width must be a finite number between 120 and 360".into());
        }
        for (key, value) in [
            ("font.size", cfg.font.size),
            ("font.line_height", cfg.font.line_height),
        ] {
            if !value.is_finite() || value <= 0.0 {
                return Err(format!("{key} must be a positive finite number"));
            }
        }
        if crate::Palette::by_name(&cfg.theme).is_none() {
            return Err(format!("Unknown theme '{}'", cfg.theme));
        }
        for (mode, map) in [("normal", &cfg.keys.normal), ("visual", &cfg.keys.visual)] {
            vim::KeymapTrie::from_string_map(map).map_err(|err| format!("keys.{mode}: {err}"))?;
        }
        for rule in &cfg.hints.rules {
            vim::HintRule::new(&rule.name, &rule.pattern)
                .map_err(|err| format!("hints.rules ({}): {err}", rule.name))?;
        }
        Ok(cfg)
    }

    pub fn load_or_default() -> (Self, Option<String>) {
        Self::config_path()
            .as_deref()
            .map(Self::load_path)
            .unwrap_or_default()
    }

    fn load_path(path: &Path) -> (Self, Option<String>) {
        let result = match fs::read_to_string(path) {
            Ok(src) => Self::parse_toml(&src),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return (Self::default(), None),
            Err(err) => Err(err.to_string()),
        };
        match result {
            Ok(cfg) => (cfg, None),
            Err(err) => (
                Self::default(),
                Some(format!("Could not load {}: {err}", path.display())),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ui_settings() {
        let cfg = Config::parse_toml("[ui]\nmin_contrast=4.5\nvisual_bell=false").unwrap();
        assert_eq!(crate::SessionConfig::from_config(&cfg).min_contrast, 4.5);
        assert!(!cfg.ui.visual_bell);
        assert_eq!(cfg.ui.bell_duration_ms, 120);
        for bad in ["nan", "inf", "0.9", "21.1"] {
            assert!(Config::parse_toml(&format!("[ui]\nmin_contrast={bad}")).is_err());
        }
    }

    use super::*;
    #[test]
    fn partial_config_and_session() {
        let cfg = Config::parse_toml(
            r#"
theme = "nord"
[font]
family = "Mono"
[shell]
program = "bash"
args = ["-l"]
integration = false
start_in_normal_mode = false
[scrollback]
lines = 123
"#,
        )
        .unwrap();
        assert_eq!(cfg.font.size, 14.);
        assert_eq!(cfg.font.line_height, 1.35);
        assert_eq!(cfg.vim.timeout_ms, 1000);
        assert!(cfg.vim.clipboard_unnamedplus);
        assert_eq!(
            Config::parse_toml(&toml::to_string(&cfg).unwrap()).unwrap(),
            cfg
        );
        let session = crate::SessionConfig::from_config(&cfg);
        assert_eq!(session.shell_program, cfg.shell.program);
        assert_eq!(session.shell_args, ["-l"]);
        assert!(!session.shell_integration && !session.start_in_normal_mode);
        assert_eq!(session.scrollback_lines, 123);
        assert_eq!(session.palette, crate::Palette::by_name("nord").unwrap());
    }
    #[test]
    fn keymap_validation() {
        let cfg = Config::parse_toml("[keys.normal]\n'<leader>y'='yio'").unwrap();
        assert_eq!(cfg.keys.normal["<leader>y"], "yio");
        assert!(cfg.keys.visual.is_empty());
        for mapping in ["'<Bogus>'='x'", "'x'='<C-Bad>'", "''='x'"] {
            let err = Config::parse_toml(&format!("[keys.visual]\n{mapping}")).unwrap_err();
            assert!(err.contains("keys.visual"));
        }
        let cfg = Config::parse_toml(
            r#"
[hints]
alphabet = "asdf"
[[hints.rules]]
name = "jira"
pattern = "[A-Z]+-\\d+"
"#,
        )
        .unwrap();
        assert_eq!(cfg.hints.alphabet, "asdf");
        assert_eq!(cfg.hints.compile_rules().len(), 1);
        let bad = Config::parse_toml("[[hints.rules]]\nname = 'bad'\npattern = '[unclosed'\n")
            .unwrap_err();
        assert!(bad.contains("hints.rules"));
    }
    #[test]
    fn defaults_and_errors() {
        assert_eq!(Config::parse_toml("").unwrap(), Config::default());
        for bad in [
            "bad=1",
            "[vim]\nbad=true",
            "[font]\nsize=nan",
            "theme='unknown'",
            "[shell",
        ] {
            assert!(Config::parse_toml(bad).is_err());
        }
        let path =
            std::env::temp_dir().join(format!("viminal-{}.toml", crate::shell::generate_nonce()));
        assert_eq!(Config::load_path(&path), (Config::default(), None));
        fs::write(&path, "[broken").unwrap();
        let (cfg, err) = Config::load_path(&path);
        fs::remove_file(&path).unwrap();
        assert_eq!(cfg, Config::default());
        assert!(err.unwrap().contains(&path.display().to_string()));
    }
}
