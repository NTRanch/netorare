//! Read-only census of model artefacts on disk.
//!
//! The census reports what is present — path, kind, size —
//! and nothing more. It never loads a model. Every GGUF
//! artefact is reported with `intake_state: "unscanned"`:
//! under the estate GGUF intake gate, an artefact may not
//! be loaded, served, or trained from until gguf-radar has
//! scanned it, and the five poisoned repos of 2026-11 are
//! hard-excluded by name regardless of scan result. The
//! census carries that law in its output so no consumer
//! can mistake presence for clearance.

use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Hard exclusions from the GGUF intake gate (Owner ruling
/// 2026-11-29, extended to Ollama pulls 2026-11-30). An
/// artefact whose path names one of these publishers is
/// reported as hard-excluded, never as merely unscanned.
pub const HARD_EXCLUDED_PUBLISHERS: [&str; 2] = ["mir2k", "timdedid"];

/// The hard cap on census entries per call: a census is a
/// bounded read, not a filesystem walk without end.
pub const MAX_ENTRIES: usize = 512;

/// One artefact's kind, from its extension.
pub fn kind_of(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "gguf" => Some("gguf"),
        "safetensors" => Some("safetensors"),
        "bin" => Some("weights-bin"),
        "pt" | "pth" => Some("torch-checkpoint"),
        _ => None,
    }
}

/// Whether the path names a hard-excluded publisher
/// (case-insensitive, any path component).
pub fn hard_excluded(path: &Path) -> bool {
    let text = path.to_string_lossy().to_ascii_lowercase();
    HARD_EXCLUDED_PUBLISHERS
        .iter()
        .any(|publisher| text.split(['/', '\\']).any(|part| part.contains(publisher)))
}

/// Census one directory (non-recursive beyond one level of
/// subdirectories, so a model folder layout is covered).
pub fn census_dir(root: &Path) -> Result<Value, String> {
    if !root.is_dir() {
        return Err(format!(
            "census root is not a directory: {}",
            root.display()
        ));
    }
    let mut entries: Vec<Value> = Vec::new();
    let mut stack: Vec<(std::path::PathBuf, u32)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let read = match std::fs::read_dir(&dir) {
            Ok(read) => read,
            Err(e) => return Err(format!("cannot read {}: {e}", dir.display())),
        };
        for item in read.flatten() {
            let path = item.path();
            if path.is_dir() {
                if depth < 1 {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            let Some(kind) = kind_of(&path) else { continue };
            if entries.len() >= MAX_ENTRIES {
                return Ok(json!({
                    "root": root.display().to_string(),
                    "entries": entries,
                    "truncated": true,
                    "truncation_cap": MAX_ENTRIES,
                }));
            }
            let size = item.metadata().map(|m| m.len()).unwrap_or(0);
            let intake = if hard_excluded(&path) {
                "hard-excluded"
            } else if kind == "gguf" {
                "unscanned"
            } else {
                "not-a-gguf"
            };
            entries.push(json!({
                "path": path.display().to_string(),
                "kind": kind,
                "bytes": size,
                "intake_state": intake,
            }));
        }
    }
    entries.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    Ok(json!({
        "root": root.display().to_string(),
        "entries": entries,
        "truncated": false,
        "intake_law": "No GGUF artefact may be loaded, served, or trained from before a gguf-radar scan; hard-excluded publishers are refused regardless of scan result.",
    }))
}

/// sha256 of a file's bytes, for provenance records.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Ok(format!("{:x}", hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hard_exclusion_matches_by_component() {
        assert!(hard_excluded(Path::new("/models/Mir2k/foo.gguf")));
        assert!(hard_excluded(Path::new("/models/timdedid-x/bar.gguf")));
        assert!(!hard_excluded(Path::new("/models/qompass/baz.gguf")));
    }

    #[test]
    fn kind_detection_is_extension_exact() {
        assert_eq!(kind_of(Path::new("a.gguf")), Some("gguf"));
        assert_eq!(kind_of(Path::new("a.SAFETENSORS")), Some("safetensors"));
        assert_eq!(kind_of(Path::new("a.txt")), None);
        assert_eq!(kind_of(Path::new("gguf")), None);
    }
}
