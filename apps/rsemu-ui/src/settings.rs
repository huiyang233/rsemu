//! Persisted UI preferences: theme mode (`Dark` / `Light`), language (`Zh` / `En`),
//! collapsible sidebar states, and last opened project file.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::i18n::Language;

/// UI color theme selectable from the Settings page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

impl ThemeMode {
    pub const fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }
}

/// CPU execution backend selectable from the top bar or Settings page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CpuEngineChoice {
    /// Pure-Rust interpreter (`rsemu-cpu-interp`, zero C dependencies, deterministic).
    Interp,
    /// QEMU TCG JIT backend (`rsemu-cpu-unicorn`, near-native speed).
    #[default]
    Unicorn,
}

impl CpuEngineChoice {
    pub const fn toggle(self) -> Self {
        match self {
            Self::Interp => Self::Unicorn,
            Self::Unicorn => Self::Interp,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Interp => "Interp",
            Self::Unicorn => "Unicorn JIT",
        }
    }

    pub const fn to_soc_engine(self) -> rsemu_soc::CpuEngine {
        match self {
            Self::Interp => rsemu_soc::CpuEngine::Interp,
            Self::Unicorn => rsemu_soc::CpuEngine::Unicorn,
        }
    }
}

/// User-facing application settings persisted under `configs/ui_settings.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiSettings {
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default)]
    pub lang: Language,
    #[serde(default)]
    pub engine: CpuEngineChoice,
    #[serde(default)]
    pub left_collapsed: bool,
    #[serde(default)]
    pub right_collapsed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_project: Option<String>,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Dark,
            lang: Language::Zh,
            engine: CpuEngineChoice::Unicorn,
            left_collapsed: false,
            right_collapsed: false,
            last_project: None,
        }
    }
}

impl UiSettings {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize settings: {e}"))?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create settings dir: {e}"))?;
        }
        fs::write(path, json)
            .map_err(|e| format!("failed to write settings '{}': {e}", path.display()))
    }
}
