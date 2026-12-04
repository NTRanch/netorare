//! Dataset manifests: the frozen, hashed file list a
//! fine-tune or LoRA job trains on.
//!
//! A manifest is a typed artefact (`netorare-dataset-
//! manifest/1`): every file under the dataset root with
//! its sha256 and size, the provenance the submitter
//! declared (source, canon references), and a manifest
//! hash over the canonical file lines. A job may only
//! run against a manifest that verifies — re-walking the
//! root and finding every file present, unchanged, and
//! unadded — so the dataset a run record names is the
//! dataset that actually trained.
//!
//! Dataset law (estate): estate-owned data only in
//! training datasets; corpus/mined/reference material
//! never enters a dataset. The manifest's provenance
//! block is where that claim is recorded and auditable.

use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::census;

/// Walk bounds: a dataset census is a bounded read.
pub const MAX_FILES: usize = 4096;
pub const MAX_DEPTH: usize = 8;

/// List every file under `root` as (relative path,
/// absolute path), sorted by relative path.
fn list_files(root: &Path) -> Result<Vec<(String, std::path::PathBuf)>, String> {
    if !root.is_dir() {
        return Err(format!(
            "dataset root is not a directory: {}",
            root.display()
        ));
    }
    let mut found: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut stack: Vec<(std::path::PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let read =
            std::fs::read_dir(&dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        for item in read.flatten() {
            let path = item.path();
            if path.is_dir() {
                if depth >= MAX_DEPTH {
                    return Err(format!(
                        "dataset tree exceeds depth bound {MAX_DEPTH} at {}",
                        path.display()
                    ));
                }
                stack.push((path, depth + 1));
                continue;
            }
            if found.len() >= MAX_FILES {
                return Err(format!("dataset exceeds file bound {MAX_FILES}"));
            }
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .display()
                .to_string();
            found.push((rel, path));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

/// The manifest hash: sha256 over the canonical
/// `relpath \0 sha256 \0 bytes \n` lines, sorted.
fn manifest_hash(files: &[Value]) -> String {
    let mut hasher = Sha256::new();
    for file in files {
        hasher.update(
            format!(
                "{}\0{}\0{}\n",
                file["path"].as_str().unwrap_or(""),
                file["sha256"].as_str().unwrap_or(""),
                file["bytes"].as_u64().unwrap_or(0)
            )
            .as_bytes(),
        );
    }
    format!("{:x}", hasher.finalize())
}

/// Create a manifest for the dataset at `root`, carrying
/// the submitter's `provenance` block verbatim.
pub fn create_manifest(root: &Path, provenance: &Value) -> Result<Value, String> {
    let listed = list_files(root)?;
    if listed.is_empty() {
        return Err(format!("dataset root holds no files: {}", root.display()));
    }
    let mut files: Vec<Value> = Vec::with_capacity(listed.len());
    let mut total_bytes: u64 = 0;
    for (rel, path) in &listed {
        let hash = census::sha256_file(path)?;
        let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        total_bytes = total_bytes.saturating_add(bytes);
        files.push(json!({"path": rel, "sha256": hash, "bytes": bytes}));
    }
    let hash = manifest_hash(&files);
    Ok(json!({
        "format": "netorare-dataset-manifest/1",
        "root": root.display().to_string(),
        "created_unix": crate::now_unix(),
        "provenance": provenance,
        "files": files,
        "file_count": listed.len(),
        "total_bytes": total_bytes,
        "manifest_hash": hash,
    }))
}

/// Verify a manifest against the live tree: the file
/// set must match exactly and every hash must recompute.
/// Returns the verdict as data (`ok` plus the named
/// differences) rather than an error, so a run record can
/// carry precisely what drifted.
pub fn verify_manifest(manifest: &Value) -> Result<Value, String> {
    if manifest["format"] != json!("netorare-dataset-manifest/1") {
        return Err("not a netorare-dataset-manifest/1 document".to_string());
    }
    let root = manifest["root"].as_str().ok_or("manifest lacks a root")?;
    let listed = list_files(Path::new(root))?;
    let live: std::collections::BTreeMap<String, std::path::PathBuf> = listed.into_iter().collect();
    let recorded = manifest["files"]
        .as_array()
        .ok_or("manifest lacks a files array")?;
    let mut missing: Vec<String> = Vec::new();
    let mut changed: Vec<String> = Vec::new();
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for file in recorded {
        let rel = file["path"].as_str().unwrap_or("").to_string();
        seen.insert(rel.clone());
        match live.get(&rel) {
            None => missing.push(rel),
            Some(path) => {
                let hash = census::sha256_file(path)?;
                if hash != file["sha256"].as_str().unwrap_or("") {
                    changed.push(rel);
                }
            }
        }
    }
    let extra: Vec<String> = live
        .keys()
        .filter(|key| !seen.contains(*key))
        .cloned()
        .collect();
    let hash_ok = manifest_hash(recorded) == manifest["manifest_hash"].as_str().unwrap_or("");
    let ok = missing.is_empty() && changed.is_empty() && extra.is_empty() && hash_ok;
    Ok(json!({
        "format": "netorare-dataset-verification/1",
        "ok": ok,
        "manifest_hash": manifest["manifest_hash"],
        "manifest_hash_recomputes": hash_ok,
        "missing": missing,
        "changed": changed,
        "extra": extra,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_dir() -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("netorare-dataset-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).expect("mkdir");
        std::fs::write(dir.join("a.txt"), b"alpha").expect("write");
        std::fs::write(dir.join("sub/b.txt"), b"beta").expect("write");
        dir
    }

    #[test]
    fn manifest_round_trips_and_detects_drift() {
        let dir = fixture_dir();
        let manifest = create_manifest(&dir, &json!({"source": "test"})).expect("create");
        assert_eq!(manifest["file_count"], json!(2));
        let verdict = verify_manifest(&manifest).expect("verify");
        assert_eq!(verdict["ok"], json!(true));
        std::fs::write(dir.join("a.txt"), b"tampered").expect("tamper");
        let verdict = verify_manifest(&manifest).expect("verify after tamper");
        assert_eq!(verdict["ok"], json!(false));
        assert_eq!(verdict["changed"], json!(["a.txt"]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_dataset_is_an_error() {
        let dir = std::env::temp_dir().join(format!("netorare-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        assert!(create_manifest(&dir, &json!({})).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
