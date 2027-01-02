//! Dynamic SoC catalog indexing every manifest under `configs/soc/`.

use std::fs;
use std::path::{Path, PathBuf};

use rsemu_soc::SocBuilder;

/// Entry describing one discoverable SoC JSON manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocEntry {
    pub name: String,
    pub family: String,
    pub path: PathBuf,
    pub is_riscv: bool,
}

impl SocEntry {
    /// Vendor display group used for collapsible tree headers in the `SoC` section.
    pub fn vendor(&self) -> &'static str {
        if self.name.starts_with("stm32") || self.family.starts_with("stm32") {
            "ST (STM32)"
        } else if self.name.starts_with("esp32") || self.family.starts_with("esp32") {
            "Espressif (ESP32)"
        } else {
            "Other"
        }
    }
}

/// Scans `configs/soc/` recursively and returns a sorted catalog of SoC manifests.
pub fn scan_soc_catalog(repo_root: &Path) -> Vec<SocEntry> {
    let soc_root = repo_root.join("configs/soc");
    let mut entries = Vec::new();
    collect_dir(&soc_root, "core", &mut entries);
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries.dedup_by(|a, b| a.name == b.name);
    entries
}

fn collect_dir(dir: &Path, family: &str, out: &mut Vec<SocEntry>) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<_> = read.filter_map(Result::ok).collect();
    items.sort_by_key(std::fs::DirEntry::file_name);

    for item in items {
        let path = item.path();
        if path.is_dir() {
            let sub = path.file_name().and_then(|s| s.to_str()).unwrap_or(family);
            collect_dir(&path, sub, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("json")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            let is_riscv = family.starts_with("esp32") || stem.starts_with("esp32");
            out.push(SocEntry {
                name: stem.to_string(),
                family: family.to_string(),
                path,
                is_riscv,
            });
        }
    }
}

/// Filters the catalog by case-insensitive substring match against name or family.
pub fn filter_catalog<'a>(catalog: &'a [SocEntry], query: &str) -> Vec<&'a SocEntry> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return catalog.iter().collect();
    }
    catalog
        .iter()
        .filter(|e| {
            e.name.to_ascii_lowercase().contains(&q) || e.family.to_ascii_lowercase().contains(&q)
        })
        .collect()
}

/// Resolves a SoC manifest path by name, falling back across known family subdirectories.
pub fn resolve_soc_path(repo_root: &Path, soc: &str) -> Result<PathBuf, String> {
    let root = repo_root.join("configs/soc");
    let filename = format!("{soc}.json");
    for sub in ["esp32", "stm32f1", "stm32f4", "stm32g4", ""] {
        let candidate = if sub.is_empty() {
            root.join(&filename)
        } else {
            root.join(sub).join(&filename)
        };
        if candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "SoC manifest '{soc}' not found under '{}'",
        root.display()
    ))
}

/// Reads the raw JSON manifest for an SoC entry.
pub fn read_soc_json(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("failed to read '{}': {e}", path.display()))
}

/// Validates JSON against `SocConfig` schema and writes it to `configs/soc/<family>/<name>.json`.
pub fn save_soc_json(
    repo_root: &Path,
    family: &str,
    name: &str,
    raw_json: &str,
) -> Result<PathBuf, String> {
    let clean_name = name.trim();
    if clean_name.is_empty()
        || !clean_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err("SoC name must use letters, digits, '_' or '-'".to_string());
    }
    let clean_family = family.trim();
    if clean_family.is_empty()
        || !clean_family
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err("SoC family must use letters, digits, '_' or '-'".to_string());
    }
    // Validate JSON schema strictly before persisting to disk.
    let _parsed = SocBuilder::load_config_str(raw_json)?;
    let dir = if clean_family == "core" {
        repo_root.join("configs/soc")
    } else {
        repo_root.join("configs/soc").join(clean_family)
    };
    fs::create_dir_all(&dir).map_err(|e| format!("failed to create '{}': {e}", dir.display()))?;
    let path = dir.join(format!("{clean_name}.json"));
    fs::write(&path, raw_json).map_err(|e| format!("failed to write '{}': {e}", path.display()))?;
    Ok(path)
}

/// Imports an external SoC JSON file, validates its schema, and copies it into `configs/soc/`.
pub fn import_soc_json_file(
    repo_root: &Path,
    src_path: &Path,
) -> Result<(String, String, PathBuf), String> {
    let raw = read_soc_json(src_path)?;
    let parsed = SocBuilder::load_config_str(&raw)?;
    let name = parsed.id.trim().to_string();
    let family = if name.starts_with("stm32f1") {
        "stm32f1"
    } else if name.starts_with("stm32f4") {
        "stm32f4"
    } else if name.starts_with("stm32g4") {
        "stm32g4"
    } else if name.starts_with("esp32") {
        "esp32"
    } else {
        "core"
    }
    .to_string();
    let dst = save_soc_json(repo_root, &family, &name, &raw)?;
    Ok((name, family, dst))
}

/// Deletes an SoC JSON manifest file from disk.
pub fn delete_soc_json(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("SoC file '{}' does not exist", path.display()));
    }
    fs::remove_file(path).map_err(|e| format!("failed to delete '{}': {e}", path.display()))
}

/// Minimal valid STM32-style JSON template for adding a brand new chip definition.
#[cfg(test)]
pub fn new_soc_template(name: &str) -> String {
    format!(
        r#"{{
  "id": "{name}",
  "name": "{name}",
  "arch": "arm_m",
  "cpu_profile": "cortex_m4",
  "intc": "arm_nvic",
  "entry_addr": "0x08000000",
  "cpu_clock_domain": "cpu",
  "default_clocks": {{
    "sysclk": 168000000,
    "cpu": 168000000,
    "hclk": 168000000,
    "pclk1": 42000000,
    "pclk2": 84000000
  }},
  "memory_regions": [
    {{ "name": "flash", "start": "0x08000000", "size": "0x100000", "writable": false, "executable": true }},
    {{ "name": "sram",  "start": "0x20000000", "size": "0x20000",  "writable": true,  "executable": true }}
  ],
  "aliases": [],
  "bitbands": [],
  "fallback_ranges": [
    {{ "start": "0x40000000", "end": "0x40030000" }}
  ],
  "peripherals": []
}}
"#
    )
}
