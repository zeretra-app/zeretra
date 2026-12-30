//! Reads oracle's contract (`backend/oracle/contract/`): the event proto, the candle schema and
//! its fixtures, and the batch vectors. Candles stay JSON values here: they're checked against the
//! schema, not parsed into the oracle's types.

use serde::Deserialize;
use std::path::{Path, PathBuf};

/// The contract folder, relative to this crate.
pub const CONTRACT_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contract");

/// The Protobuf include root (`docs/architecture.md` §11.2): import paths start with the service.
pub const PROTO_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");

/// cost-basis's shared building blocks, which the candle schema refers to.
pub const COMMON_SCHEMA: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../cost-basis/contract/facts/common.schema.json"
);

/// The release every component shares (`release.toml` at the repository root).
pub const RELEASE_FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../../release.toml");

/// Every problem a batch can be refused for (`contract/vectors/README.md`), in the order checked.
pub const PROBLEMS: [&str; 10] = [
    "empty_batch",
    "id_mismatch",
    "asset_is_quote",
    "misaligned_open_time",
    "low_above_open_or_close",
    "high_below_open_or_close",
    "not_closed",
    "mixed_series",
    "positions_not_consecutive",
    "repeated_candle",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub description: String,
    pub batch: Vec<serde_json::Value>,
    pub expected: Expected,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expected {
    pub valid: bool,
    /// A valid batch's hash.
    #[serde(default)]
    pub batch_hash: Option<String>,
    /// A valid batch's event.
    #[serde(default)]
    pub event: Option<Event>,
    /// Why an invalid batch is refused.
    #[serde(default)]
    pub problem: Option<String>,
    /// The position of the candle that causes it, when one does.
    #[serde(default)]
    pub at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub id: String,
    pub key: String,
    pub scope: String,
    /// `PricesObserved` in Protobuf's JSON mapping, without `batchRef`.
    pub payload: serde_json::Value,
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

/// Reads and parses any JSON file.
pub fn load_json(path: &Path) -> Result<serde_json::Value, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Reads and parses one batch case.
pub fn load_case(path: &Path) -> Result<Case, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// The contract path for a relative one.
pub fn contract_path(relative: &str) -> PathBuf {
    Path::new(CONTRACT_DIR).join(relative)
}

/// The release, as (major, minor, patch).
pub fn semver(text: &str) -> (u64, u64, u64) {
    let parts: Vec<u64> = text
        .split('.')
        .map(|p| {
            p.parse()
                .unwrap_or_else(|_| panic!("{text} isn't a semver"))
        })
        .collect();
    assert_eq!(parts.len(), 3, "{text} isn't a semver");
    (parts[0], parts[1], parts[2])
}
