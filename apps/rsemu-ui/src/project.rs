//! Serializable workbench project file (`*.rsemu.json`).
//!
//! Saves the selected SoC, board peripheral bindings, firmware path, logic analyzer probes,
//! breakpoints, simulation speed, and SVD focus so reopening resumes seamlessly.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::board::BoardConfig;

/// Saved breakpoint entry inside a project file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedBreakpoint {
    pub addr: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Complete debuggable project snapshot persisted to disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectConfig {
    pub name: String,
    pub soc: String,
    pub firmware_path: String,
    pub board: BoardConfig,
    #[serde(default)]
    pub breakpoints: Vec<SavedBreakpoint>,
    #[serde(default)]
    pub svd_periph: String,
    #[serde(default)]
    pub svd_reg: String,
}

impl ProjectConfig {
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize project: {e}"))?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| format!("failed to create project dir: {e}"))?;
        }
        fs::write(path, json)
            .map_err(|e| format!("failed to write project '{}': {e}", path.display()))
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read project '{}': {e}", path.display()))?;
        serde_json::from_str(&raw)
            .map_err(|e| format!("failed to parse project '{}': {e}", path.display()))
    }
}
