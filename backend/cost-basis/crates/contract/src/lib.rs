//! Reads cost-basis's contract (`backend/cost-basis/contract/`): the fact schemas, their catalog
//! and fixtures, and the golden vectors (spec R4). Facts stay JSON values here: they're checked
//! against the schemas, not parsed into engine types. Expected outputs keep a provisional format
//! (`contract/vectors/README.md`).

use serde::Deserialize;
use std::path::{Path, PathBuf};

/// The contract folder, relative to this crate.
pub const CONTRACT_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contract");

/// The golden vectors.
pub const VECTORS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contract/vectors");

/// The fact schemas, their catalog and fixtures.
pub const FACTS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contract/facts");

/// The release every component shares (`release.toml` at the repository root).
pub const RELEASE_FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../../release.toml");

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub description: String,
    pub book: Book,
    /// Every asset's scale is an `asset_info/1` fact among them.
    pub facts: Vec<serde_json::Value>,
    /// Each fact's `recorded_at` (record metadata, beside the fact), by fact ID. Needed only
    /// when a period is closed.
    #[serde(default)]
    pub recorded_at: std::collections::BTreeMap<String, String>,
    /// When present, the book as known then (spec §13): only facts recorded by then count.
    /// Every fact then needs its `recorded_at`.
    #[serde(default)]
    pub known_as_of: Option<String>,
    pub expected: Expected,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Book {
    pub method: String,
    pub reporting_currency: String,
    pub regime: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expected {
    pub realizations: Vec<serde_json::Value>,
    pub income: Vec<serde_json::Value>,
    pub expenses: Vec<serde_json::Value>,
    pub open: Vec<serde_json::Value>,
    /// Each balance snapshot's comparison (absent: none).
    #[serde(default)]
    pub reconciliation: Vec<serde_json::Value>,
    pub diagnostics: Vec<serde_json::Value>,
    /// The periods the book files (absent: none).
    #[serde(default)]
    pub filing: Vec<serde_json::Value>,
    /// The aliases applied (absent: none).
    #[serde(default)]
    pub aliases: Vec<serde_json::Value>,
    /// The graph, when the case checks it (absent: not checked, though every case's graph is
    /// still checked against the rules it's built by).
    #[serde(default)]
    pub graph: Option<serde_json::Value>,
}

/// Every JSON file under `dir`, sorted by path so runs are deterministic.
pub fn json_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in std::fs::read_dir(&current)? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|ext| ext == "json") {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

/// Reads and parses one case.
pub fn load_case(path: &Path) -> Result<Case, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Reads and parses any JSON file.
pub fn load_json(path: &Path) -> Result<serde_json::Value, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}
