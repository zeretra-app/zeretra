//! Loads the golden vectors from `backend/cost-basis/contract/vectors` (spec R4). The format is
//! provisional (`contract/vectors/README.md`): facts and expected outputs stay JSON values until the fact
//! schema is settled.

use serde::Deserialize;
use std::path::{Path, PathBuf};

/// Where the vectors live, relative to this crate.
pub const VECTORS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contract/vectors");

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub description: String,
    pub book: Book,
    pub assets: Vec<Asset>,
    pub facts: Vec<serde_json::Value>,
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
pub struct Asset {
    pub id: String,
    pub scale: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expected {
    pub realizations: Vec<serde_json::Value>,
    pub open: Vec<serde_json::Value>,
    pub diagnostics: Vec<serde_json::Value>,
}

/// Every case file under `dir`, sorted by path so runs are deterministic.
pub fn case_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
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
pub fn load(path: &Path) -> Result<Case, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}
