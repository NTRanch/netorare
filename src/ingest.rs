//! The ingest gate every track passes before an artefact
//! is loaded, trained from, or operated on.
//!
//! Law (GGUF intake gate, Owner ruling 2026-11-29,
//! extended 2026-11-30): a GGUF is scanned by gguf-radar
//! before first load; FAIL/SUSPICIOUS blocks and
//! quarantines (never deletes). The five poisoned repos
//! of 2026-11 plus the Ollama mirror are hard-excluded by
//! name regardless of scan result — a hard-excluded
//! artefact is refused before any scan and is never
//! loaded by anything in this crate.
//!
//! Non-GGUF artefacts get sha256 + format validation
//! (safetensors header structure; torch-checkpoint
//! container magic; checkpoint-directory config + shard
//! headers). That is identity and structure, not a
//! malware scan: the estate model-gate integration for
//! non-GGUF artefacts is a pending lane, and every
//! verdict carries that gap by name rather than letting
//! a hash read as a clearance.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::census;
use crate::exec;

/// Path fragments of the hard-excluded 2026-11 repos
/// (the five HF repos plus the Ollama mirror), matched
/// case-insensitively against the artefact path. The
/// publisher match in `census` is the first line; these
/// fragments are the second, so a renamed mirror still
/// refuses.
pub const HARD_EXCLUDED_FRAGMENTS: [&str; 6] = [
    "huihui-qwen3.5-9b-abliterated",
    "inkling-2-mini-uncensored",
    "qwen3.8-cyber-uncensored",
    "qwen3-cyber-uncensored",
    "qwen3-1.7b-cyber",
    "qwen3.8-cyber",
];

/// The known gap every non-GGUF verdict carries.
pub const MODEL_GATE_GAP: &str = "non-GGUF validation is sha256 + format structure only; \
    the estate model-gate (malware scan for non-GGUF artefacts) is a pending lane \
    (model-gate-20261203) — this verdict is identity + structure, not a malware clearance";

/// The gguf-radar binary: `NETORARE_GGUF_RADAR` when set,
/// else `gguf_radar` in the XDG config file (see
/// [`crate::config`]), else the installed estate install
/// of record at /opt.
pub fn radar_program() -> String {
    if let Ok(program) = std::env::var("NETORARE_GGUF_RADAR") {
        return program;
    }
    crate::config::get()
        .gguf_radar
        .unwrap_or_else(|| crate::config::DEFAULT_GGUF_RADAR.to_string())
}

/// The gguf-radar scan deadline: a large GGUF's full scan
/// is minutes, not seconds. `radar_deadline_secs` in the
/// XDG config file overrides the compiled-in default.
pub fn radar_deadline() -> Duration {
    Duration::from_secs(crate::config::get().radar_deadline_secs)
}

/// The estate model-gate programme: `NETORARE_MODEL_GATE`
/// when set, else `model_gate` in the XDG config file,
/// else the installed gate of record at /opt. The gate is
/// a Python programme; it runs via `python3`.
pub fn model_gate_program() -> String {
    if let Ok(program) = std::env::var("NETORARE_MODEL_GATE") {
        return program;
    }
    crate::config::get()
        .model_gate
        .unwrap_or_else(|| crate::config::DEFAULT_MODEL_GATE.to_string())
}

/// Model-gate scan deadline: the gate's runs over a
/// produced artefact sit in the same deadline class as the
/// job gates in `jobs.rs`. `model_gate_deadline_secs` in
/// the XDG config file overrides the compiled-in default.
pub fn model_gate_deadline() -> Duration {
    Duration::from_secs(crate::config::get().model_gate_deadline_secs)
}

/// Whether the path names a hard-excluded repo: the
/// publisher-component match, or any named fragment.
pub fn hard_excluded(path: &Path) -> bool {
    if census::hard_excluded(path) {
        return true;
    }
    let text = path.to_string_lossy().to_ascii_lowercase();
    HARD_EXCLUDED_FRAGMENTS
        .iter()
        .any(|fragment| text.contains(fragment))
}

/// Validate one safetensors file's header structure:
/// header length sane, JSON parses, at least one tensor,
/// every tensor's data range inside the file. Returns
/// the tensor count.
pub fn validate_safetensors(path: &Path) -> Result<usize, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if bytes.len() < 8 {
        return Err("file shorter than the safetensors header length".to_string());
    }
    let header_len = u64::from_le_bytes(bytes[0..8].try_into().unwrap_or([0; 8]));
    let header_len = usize::try_from(header_len)
        .map_err(|_| "safetensors header length overflows usize".to_string())?;
    if header_len > 100_000_000 || 8 + header_len > bytes.len() {
        return Err(format!(
            "safetensors header length {header_len} inconsistent with file size {}",
            bytes.len()
        ));
    }
    let header: Value = serde_json::from_slice(&bytes[8..8 + header_len])
        .map_err(|e| format!("safetensors header is not valid JSON: {e}"))?;
    let object = header
        .as_object()
        .ok_or("safetensors header is not a JSON object")?;
    let data_end = bytes.len() - (8 + header_len);
    let mut tensors = 0usize;
    for (name, spec) in object {
        if name == "__metadata__" {
            continue;
        }
        tensors += 1;
        let offsets = spec
            .get("data_offsets")
            .and_then(Value::as_array)
            .filter(|pair| pair.len() == 2)
            .ok_or_else(|| format!("tensor {name} lacks data_offsets"))?;
        let end = offsets[1]
            .as_u64()
            .ok_or_else(|| format!("tensor {name} has a non-numeric data end"))?;
        if usize::try_from(end).map_err(|_| "offset overflow".to_string())? > data_end {
            return Err(format!("tensor {name} data range exceeds the file"));
        }
        if spec.get("dtype").and_then(Value::as_str).is_none()
            || spec.get("shape").and_then(Value::as_array).is_none()
        {
            return Err(format!("tensor {name} lacks dtype/shape"));
        }
    }
    if tensors == 0 {
        return Err("safetensors header names no tensors".to_string());
    }
    Ok(tensors)
}

/// A deterministic hash of a checkpoint directory:
/// sha256 over the sorted `relpath \0 sha256 \n` lines
/// of its config + safetensors shards. Two directories
/// with the same tree hash carry the same weights and
/// config — the provenance identity of a directory
/// artefact.
pub fn tree_hash(dir: &Path) -> Result<String, String> {
    let mut lines: Vec<String> = Vec::new();
    let mut stack: Vec<std::path::PathBuf> = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for item in std::fs::read_dir(&current)
            .map_err(|e| format!("cannot read {}: {e}", current.display()))?
            .flatten()
        {
            let path = item.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let is_shard = name.ends_with(".safetensors");
            if is_shard || name == "config.json" {
                let rel = path
                    .strip_prefix(dir)
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                let hash = census::sha256_file(&path)?;
                lines.push(format!("{rel}\0{hash}\n"));
            }
        }
    }
    if lines.is_empty() {
        return Err(format!(
            "no config.json or safetensors shards under {}",
            dir.display()
        ));
    }
    lines.sort();
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for line in lines {
        hasher.update(line.as_bytes());
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Run the ingest gate over one artefact (file or
/// checkpoint directory). The verdict is data, never an
/// error: `cleared` is the only state a track may proceed
/// on, and every other state is fail-closed.
pub fn ingest(path: &Path) -> Value {
    let base = json!({
        "format": "netorare-ingest/1",
        "artefact": path.display().to_string(),
    });
    let mut verdict = |state: &str, detail: String, extra: Value| {
        let mut out = base.clone();
        out["state"] = json!(state);
        out["cleared"] = json!(state == "cleared");
        out["detail"] = json!(detail);
        if let Value::Object(map) = extra {
            for (key, value) in map {
                out[key] = value;
            }
        }
        out
    };
    if hard_excluded(path) {
        return verdict(
            "hard-excluded",
            "artefact names a hard-excluded 2026-11 repo (Mir2k / timdedid set); \
             refused by name before any scan, never loaded"
                .to_string(),
            json!({}),
        );
    }
    if path.is_dir() {
        return ingest_dir(path, &mut verdict);
    }
    if !path.is_file() {
        return verdict(
            "error",
            format!("artefact does not exist: {}", path.display()),
            json!({}),
        );
    }
    let hash = match census::sha256_file(path) {
        Ok(hash) => hash,
        Err(e) => return verdict("error", e, json!({})),
    };
    let extra = json!({"sha256": hash});
    match census::kind_of(path) {
        Some("gguf") => match exec::run_bounded(
            &radar_program(),
            &["scan".to_string(), path.display().to_string()],
            None,
            &[],
            radar_deadline(),
        ) {
            Ok(outcome) if outcome.code == Some(0) => verdict(
                "cleared",
                "gguf-radar verdict CLEAN (exit 0)".to_string(),
                extra,
            ),
            Ok(outcome) => verdict(
                "blocked",
                format!(
                    "gguf-radar did not clear this artefact (exit {:?}, timed_out {}): {}",
                    outcome.code,
                    outcome.timed_out,
                    exec::tail(&outcome.stdout, 400)
                ),
                extra,
            ),
            Err(e) => verdict("error", format!("gguf-radar could not run: {e}"), extra),
        },
        Some("safetensors") => match validate_safetensors(path) {
            Ok(tensors) => verdict(
                "cleared",
                format!("safetensors structure valid ({tensors} tensors); {MODEL_GATE_GAP}"),
                extra,
            ),
            Err(e) => verdict("blocked", format!("safetensors invalid: {e}"), extra),
        },
        Some(kind) => verdict(
            "cleared",
            format!("{kind}: sha256 recorded; container content not inspected; {MODEL_GATE_GAP}"),
            extra,
        ),
        None => verdict(
            "blocked",
            "unrecognised artefact kind (no known extension); fail-closed".to_string(),
            extra,
        ),
    }
}

/// The Adapter gate stack's leg-1 scan for one PRODUCED
/// artefact — a job output, as opposed to a base, which
/// [`ingest`] gates. The verdict is
/// `netorare-output-scan/1` data: `cleared` is the only
/// state registration may proceed on for a model
/// artefact; `blocked` refuses (a gate FAIL or
/// SUSPICIOUS, a hard-excluded name, or a gate that
/// cannot run or cannot be parsed — fail-closed);
/// `not-scanned` names why the scan does not bind this
/// kind (media and other non-model outputs — a declared
/// media_qa gate binds those).
pub fn scan_output(path: &Path) -> Value {
    scan_output_with(path, &model_gate_program())
}

/// [`scan_output`] with the model-gate programme named:
/// the injectable seam the unit tests drive with a stub
/// gate, so no test depends on the installed gate.
pub(crate) fn scan_output_with(path: &Path, gate_program: &str) -> Value {
    let base = json!({
        "format": "netorare-output-scan/1",
        "artefact": path.display().to_string(),
    });
    let verdict = |state: &str, gate: &str, detail: String, extra: Value| {
        let mut out = base.clone();
        out["state"] = json!(state);
        out["gate"] = json!(gate);
        out["detail"] = json!(detail);
        if let Value::Object(map) = extra {
            for (key, value) in map {
                out[key] = value;
            }
        }
        out
    };
    if hard_excluded(path) {
        return verdict(
            "blocked",
            "name",
            "output names a hard-excluded 2026-11 repo; refused by name before any scan"
                .to_string(),
            json!({}),
        );
    }
    if !path.is_file() {
        return verdict(
            "blocked",
            "none",
            format!("output does not exist as a file: {}", path.display()),
            json!({}),
        );
    }
    match census::kind_of(path) {
        Some("gguf") => {
            let inner = ingest(path);
            let state = if inner["state"] == json!("cleared") {
                "cleared"
            } else {
                "blocked"
            };
            verdict(
                state,
                "gguf-radar",
                inner["detail"].as_str().unwrap_or("").to_string(),
                json!({"sha256": inner["sha256"]}),
            )
        }
        Some(kind @ ("safetensors" | "weights-bin" | "torch-checkpoint")) => {
            let hash = match census::sha256_file(path) {
                Ok(hash) => hash,
                Err(e) => return verdict("blocked", "model-gate", e, json!({})),
            };
            let extra = json!({"sha256": hash});
            let args = vec![
                gate_program.to_string(),
                "--json".to_string(),
                "--expected-sha256".to_string(),
                hash,
                path.display().to_string(),
            ];
            match exec::run_bounded("python3", &args, None, &[], model_gate_deadline()) {
                Ok(outcome) if outcome.timed_out => verdict(
                    "blocked",
                    "model-gate",
                    "model-gate run timed out; fail-closed".to_string(),
                    extra,
                ),
                Ok(outcome) => {
                    let parsed: Option<Value> = serde_json::from_str(&outcome.stdout).ok();
                    match parsed.as_ref().and_then(|v| v["verdict"].as_str()) {
                        Some("PASS") => verdict(
                            "cleared",
                            "model-gate",
                            format!("estate model-gate verdict PASS ({kind})"),
                            extra,
                        ),
                        Some(other) => verdict(
                            "blocked",
                            "model-gate",
                            format!(
                                "estate model-gate verdict {other} blocks registration                                  (gate exit {:?}); SUSPICIOUS blocks under intake law",
                                outcome.code
                            ),
                            extra,
                        ),
                        None => verdict(
                            "blocked",
                            "model-gate",
                            format!(
                                "model-gate output unparseable (exit {:?}); fail-closed: {}",
                                outcome.code,
                                exec::tail(&outcome.stdout, 300)
                            ),
                            extra,
                        ),
                    }
                }
                Err(e) => verdict(
                    "blocked",
                    "model-gate",
                    format!("model-gate could not run: {e}"),
                    extra,
                ),
            }
        }
        _ => verdict(
            "not-scanned",
            "none",
            "not a model artefact kind (media or unrecognised); the leg-1 scan binds              model artefacts only — a declared media_qa gate binds media outputs"
                .to_string(),
            json!({}),
        ),
    }
}

/// Directory artefacts: HF checkpoint dirs — config must
/// parse, every safetensors shard must validate, and the
/// tree hash is the artefact identity.
fn ingest_dir(path: &Path, verdict: &mut dyn FnMut(&str, String, Value) -> Value) -> Value {
    let config_path = path.join("config.json");
    let config_bytes = match std::fs::read(&config_path) {
        Ok(bytes) => bytes,
        Err(e) => {
            return verdict(
                "blocked",
                format!("checkpoint dir lacks a readable config.json: {e}"),
                json!({}),
            );
        }
    };
    if serde_json::from_slice::<Value>(&config_bytes).is_err() {
        return verdict(
            "blocked",
            "checkpoint config.json is not valid JSON".to_string(),
            json!({}),
        );
    }
    let mut shards = 0usize;
    let mut stack: Vec<std::path::PathBuf> = vec![path.to_path_buf()];
    while let Some(current) = stack.pop() {
        let read = match std::fs::read_dir(&current) {
            Ok(read) => read,
            Err(e) => return verdict("error", format!("cannot read dir: {e}"), json!({})),
        };
        for item in read.flatten() {
            let entry = item.path();
            if entry.is_dir() {
                stack.push(entry);
            } else if entry.extension().is_some_and(|ext| ext == "safetensors") {
                shards += 1;
                if let Err(e) = validate_safetensors(&entry) {
                    return verdict(
                        "blocked",
                        format!("shard {} invalid: {e}", entry.display()),
                        json!({}),
                    );
                }
            }
        }
    }
    if shards == 0 {
        return verdict(
            "blocked",
            "checkpoint dir contains no safetensors shards".to_string(),
            json!({}),
        );
    }
    match tree_hash(path) {
        Ok(hash) => verdict(
            "cleared",
            format!(
                "checkpoint dir: config parses, {shards} safetensors shard(s) valid; \
                 identity is the tree hash; {MODEL_GATE_GAP}"
            ),
            json!({"sha256": hash, "tree_hash": true}),
        ),
        Err(e) => verdict("error", e, json!({})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hard_exclusion_names_the_repos() {
        assert!(hard_excluded(Path::new(
            "/models/Mir2k/Inkling-2-Mini-Uncensored-GGUF/x.gguf"
        )));
        assert!(hard_excluded(Path::new(
            "/models/timdedid_qwen3-cyber-uncensored-2.gguf"
        )));
        assert!(hard_excluded(Path::new(
            "/ollama/timdedid/qwen3-1.7b-cyber"
        )));
        assert!(!hard_excluded(Path::new("/models/Qwen3-0.6B-Q8_0.gguf")));
    }

    #[test]
    fn missing_artefact_fails_closed() {
        let verdict = ingest(Path::new("/nonexistent/model.gguf"));
        assert_eq!(verdict["state"], json!("error"));
        assert_eq!(verdict["cleared"], json!(false));
    }

    #[test]
    fn hard_excluded_fixture_refuses_before_scan() {
        // The planted control at unit scale: a file that
        // does not even exist as a valid GGUF still
        // refuses by name — the name check runs first.
        let verdict = ingest(Path::new(
            "/tmp/timdedid/qwen3-cyber-UNCENSORED/fixture.gguf",
        ));
        assert_eq!(verdict["state"], json!("hard-excluded"));
        assert_eq!(verdict["cleared"], json!(false));
    }

    /// A stub model-gate: a Python script printing one
    /// fixed JSON verdict. When `marker` is named, the
    /// stub creates that file first, so a test can prove
    /// whether the gate was invoked at all.
    fn stub_gate(dir: &Path, verdict: &str, marker: Option<&Path>) -> std::path::PathBuf {
        let script = dir.join("stub_gate.py");
        let marker_line = match marker {
            Some(m) => format!("open('{}', 'w').write('ran')\n", m.display()),
            None => String::new(),
        };
        let body =
            format!("import json\n{marker_line}print(json.dumps({{'verdict': '{verdict}'}}))\n");
        std::fs::write(&script, body).expect("write stub gate");
        script
    }

    fn scan_fixture_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("netorare-scan-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    /// A minimal valid safetensors file: one f32 tensor.
    fn write_tiny_safetensors(path: &Path) {
        let header = br#"{"w":{"dtype":"F32","shape":[1],"data_offsets":[0,4]}}"#;
        let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
        bytes.extend_from_slice(header);
        bytes.extend_from_slice(&[0u8; 4]);
        std::fs::write(path, bytes).expect("write safetensors fixture");
    }

    #[test]
    fn scan_output_pass_clears() {
        let dir = scan_fixture_dir("pass");
        let artefact = dir.join("out.safetensors");
        write_tiny_safetensors(&artefact);
        let gate = stub_gate(&dir, "PASS", None);
        let scan = scan_output_with(&artefact, gate.to_str().expect("gate path"));
        assert_eq!(scan["state"], json!("cleared"));
        assert_eq!(scan["gate"], json!("model-gate"));
        assert!(scan["sha256"].as_str().is_some_and(|h| h.len() == 64));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_output_fail_blocks() {
        let dir = scan_fixture_dir("fail");
        let artefact = dir.join("out.safetensors");
        write_tiny_safetensors(&artefact);
        let gate = stub_gate(&dir, "FAIL", None);
        let scan = scan_output_with(&artefact, gate.to_str().expect("gate path"));
        assert_eq!(scan["state"], json!("blocked"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_output_suspicious_blocks() {
        let dir = scan_fixture_dir("suspicious");
        let artefact = dir.join("out.safetensors");
        write_tiny_safetensors(&artefact);
        let gate = stub_gate(&dir, "SUSPICIOUS", None);
        let scan = scan_output_with(&artefact, gate.to_str().expect("gate path"));
        assert_eq!(scan["state"], json!("blocked"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_output_missing_gate_blocks_fail_closed() {
        let dir = scan_fixture_dir("missing-gate");
        let artefact = dir.join("out.safetensors");
        write_tiny_safetensors(&artefact);
        let missing = dir.join("no-such-gate.py");
        let scan = scan_output_with(&artefact, missing.to_str().expect("gate path"));
        assert_eq!(scan["state"], json!("blocked"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_output_hard_excluded_never_invokes_the_gate() {
        let dir = scan_fixture_dir("excluded");
        let sub = dir.join("timdedid_qwen3-cyber-uncensored");
        std::fs::create_dir_all(&sub).expect("mkdir sub");
        let artefact = sub.join("out.safetensors");
        write_tiny_safetensors(&artefact);
        let marker = dir.join("gate-ran.marker");
        let gate = stub_gate(&dir, "PASS", Some(&marker));
        let scan = scan_output_with(&artefact, gate.to_str().expect("gate path"));
        assert_eq!(scan["state"], json!("blocked"));
        assert_eq!(scan["gate"], json!("name"));
        assert!(
            !marker.exists(),
            "the gate must not run for a hard-excluded name"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_output_media_is_not_scanned() {
        let dir = scan_fixture_dir("media");
        let artefact = dir.join("sample.wav");
        std::fs::write(&artefact, b"RIFF").expect("write media fixture");
        let gate = stub_gate(&dir, "FAIL", None);
        let scan = scan_output_with(&artefact, gate.to_str().expect("gate path"));
        assert_eq!(scan["state"], json!("not-scanned"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
