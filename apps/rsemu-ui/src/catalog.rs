//! Dynamic SoC catalog indexing every manifest under `configs/soc/`.

use std::fs;
use std::path::{Path, PathBuf};

/// Entry describing one discoverable SoC JSON manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocEntry {
    pub name: String,
    pub family: String,
    pub path: PathBuf,
    pub is_riscv: bool,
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
    for sub in ["", "stm32f1", "stm32f4", "stm32g4", "esp32"] {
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
