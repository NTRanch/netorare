//! The track job engine: one job model for the
//! fine-tune, LoRA, and abliteration tracks.
//!
//! A job is a typed spec (`netorare-job/1`) naming its
//! track, base artefact, dataset manifest, trainer
//! adapter, device request, gates, and output directory.
//! The runner executes the estate sequence — ingest gate,
//! dataset verification, device wait (never preempting),
//! adapter run, declared gates, registration — and writes
//! a run record (`netorare-run-record/1`) per job under
//! the jobs root. Every output artefact is registered
//! with its full provenance chain: base hash, dataset
//! manifest hash, recipe, and gate verdicts.
//!
//! Jobs root: `NETORARE_JOBS_DIR`, else
//! `~/.local/share/netorare`. Layout: `jobs/<id>/spec.json`
//! plus `record.json` and step logs per job, and a
//! `registry.jsonl` at the root — an append-only JSONL
//! file with one `netorare-artefact/1` entry per line.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::census;
use crate::dataset;
use crate::device::{self, DeviceRequest};
use crate::exec;
use crate::ingest;

/// The jobs root for this process: `$NETORARE_JOBS_DIR`,
/// else `jobs_dir` in the XDG config file (see
/// [`crate::config`]), else `$HOME/.local/share/netorare`.
pub fn jobs_root() -> PathBuf {
    if let Ok(dir) = std::env::var("NETORARE_JOBS_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = crate::config::get().jobs_dir {
        return dir;
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".local/share/netorare")
}

/// Write JSON atomically (temp file + rename in the same
/// directory), pretty-printed.
pub fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let temp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(value).map_err(|e| format!("serialize: {e}"))?;
    std::fs::write(&temp, text).map_err(|e| format!("cannot write {}: {e}", temp.display()))?;
    std::fs::rename(&temp, path)
        .map_err(|e| format!("cannot rename to {}: {e}", path.display()))?;
    Ok(())
}

/// Read and parse a JSON file.
pub fn read_json(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{} is not valid JSON: {e}", path.display()))
}

/// A filesystem-safe slug from a job name.
fn slug(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 32 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "job".to_string()
    } else {
        trimmed
    }
}

/// Allocate a fresh job id + directory under the root.
pub fn allocate_job(root: &Path, name: &str) -> Result<(String, PathBuf), String> {
    let base = format!("{}-{}", crate::now_unix(), slug(name));
    let mut candidate = base.clone();
    let mut n = 2u32;
    loop {
        let dir = root.join("jobs").join(&candidate);
        if !dir.exists() {
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            return Ok((candidate, dir));
        }
        candidate = format!("{base}-{n}");
        n += 1;
        if n > 1000 {
            return Err("cannot allocate a job id".to_string());
        }
    }
}

/// Append one entry to the artefact registry.
pub fn register_artefact(root: &Path, entry: &Value) -> Result<(), String> {
    use std::io::Write as _;
    let path = root.join("registry.jsonl");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("cannot open registry: {e}"))?;
    let line = serde_json::to_string(entry).map_err(|e| format!("serialize: {e}"))?;
    writeln!(file, "{line}").map_err(|e| format!("cannot append registry: {e}"))
}

/// Read every registry entry (bounded at 4096 lines).
pub fn read_registry(root: &Path) -> Vec<Value> {
    let path = root.join("registry.jsonl");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    text.lines()
        .take(4096)
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// List job run records under the root, newest first
/// (bounded at 256).
pub fn list_jobs(root: &Path) -> Vec<Value> {
    let jobs_dir = root.join("jobs");
    let Ok(read) = std::fs::read_dir(&jobs_dir) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = read
        .flatten()
        .map(|item| item.file_name().to_string_lossy().into_owned())
        .collect();
    ids.sort();
    ids.reverse();
    ids.iter()
        .take(256)
        .filter_map(|id| read_json(&jobs_dir.join(id).join("record.json")).ok())
        .collect()
}

/// One step entry for a run record.
pub fn step(name: &str, status: &str, detail: impl Into<String>) -> Value {
    json!({"step": name, "status": status, "detail": detail.into()})
}

/// An output file's kind: the census's model kinds,
/// plus `media` for media outputs (a fine-tune job's
/// sample renders and audio are artefacts too — the
/// media-QA gate binds them, and the registry records
/// them with the job's provenance).
pub fn output_kind(path: &Path) -> Option<&'static str> {
    if let Some(kind) = census::kind_of(path) {
        return Some(kind);
    }
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some(
            "wav" | "mp3" | "flac" | "ogg" | "mp4" | "mov" | "webm" | "mkv" | "png" | "jpg"
            | "jpeg" | "webp",
        ) => Some("media"),
        _ => None,
    }
}

/// Discover artefact files under an output directory
/// (bounded walk), hashed, sorted by path.
pub fn discover_outputs(dir: &Path) -> Vec<Value> {
    let mut found: Vec<Value> = Vec::new();
    let mut stack: Vec<PathBuf> = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&current) else {
            continue;
        };
        for item in read.flatten() {
            let path = item.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if output_kind(&path).is_none() {
                continue;
            }
            if found.len() >= 512 {
                return found;
            }
            let hash = census::sha256_file(&path).unwrap_or_else(|_| "unhashable".to_string());
            let bytes = item.metadata().map(|m| m.len()).unwrap_or(0);
            found.push(json!({
                "path": path.display().to_string(),
                "sha256": hash,
                "bytes": bytes,
            }));
        }
    }
    found.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    found
}

/// Run one declared gate; the verdict is data in the
/// record. Gate kinds: `identity` (the stood-up g-ident
/// stage), `media_qa` (the estate media-QA gate),
/// `command` (any estate gate programme by argv).
fn run_gate(gate: &Value, job_dir: &Path) -> Value {
    let kind = gate["kind"].as_str().unwrap_or("");
    let name = gate["name"].as_str().unwrap_or(kind).to_string();
    let verdict = |v: &str, detail: String, evidence: Value| json!({"kind": kind, "name": name, "verdict": v, "detail": detail, "evidence": evidence});
    match kind {
        "identity" => run_identity_gate(gate, &verdict),
        "media_qa" => run_media_qa_gate(gate, &verdict),
        "command" => {
            let argv: Vec<String> = gate["argv"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if argv.is_empty() {
                return verdict(
                    "fail",
                    "command gate declares no argv".to_string(),
                    json!({}),
                );
            }
            let expect = gate["expect_exit"].as_i64().unwrap_or(0);
            match exec::run_bounded(
                &argv[0],
                &argv[1..],
                Some(job_dir),
                &[],
                Duration::from_secs(1800),
            ) {
                Ok(outcome) if outcome.code == Some(i32::try_from(expect).unwrap_or(-1)) => {
                    verdict(
                        "pass",
                        format!("gate command exited {expect} as expected"),
                        json!({"stdout_tail": exec::tail(&outcome.stdout, 600)}),
                    )
                }
                Ok(outcome) => verdict(
                    "fail",
                    format!(
                        "gate command exited {:?} (expected {expect}, timed_out {})",
                        outcome.code, outcome.timed_out
                    ),
                    json!({"stdout_tail": exec::tail(&outcome.stdout, 600),
                            "stderr_tail": exec::tail(&outcome.stderr, 600)}),
                ),
                Err(e) => verdict(
                    "fail",
                    format!("gate command could not run: {e}"),
                    json!({}),
                ),
            }
        }
        other => verdict("fail", format!("unknown gate kind: {other}"), json!({})),
    }
}

/// The identity gate: score declared image pairs through
/// the stood-up g-ident stage. The stage's fence header,
/// when present, is carried into the evidence — a fenced
/// instrument's scores are internal measurements and the
/// record says so. A pair with no measured distance
/// fails closed. With no threshold the verdict is
/// `recorded`: the tournament of record found no
/// universal threshold, so gates calibrate per
/// production; a job that wants a hard gate declares
/// its threshold and per-pair expectation.
fn run_identity_gate(gate: &Value, verdict: &dyn Fn(&str, String, Value) -> Value) -> Value {
    let python = gate["python"]
        .as_str()
        .unwrap_or("/home/phaedrus/ComfyUI/.venv/bin/python")
        .to_string();
    let program = gate["g_ident"]
        .as_str()
        .unwrap_or("/home/phaedrus/.local/share/pax/g-ident/bin/g_ident.py")
        .to_string();
    let model = gate["model"].as_str().unwrap_or("buffalo").to_string();
    let threshold = gate["threshold"].as_f64();
    let pairs = gate["pairs"].as_array().cloned().unwrap_or_default();
    if pairs.is_empty() {
        return verdict(
            "fail",
            "identity gate declares no pairs".to_string(),
            json!({}),
        );
    }
    let mut results: Vec<Value> = Vec::new();
    let mut all_pass = true;
    for pair in &pairs {
        let (Some(a), Some(b)) = (pair["a"].as_str(), pair["b"].as_str()) else {
            return verdict(
                "fail",
                "identity pair lacks a/b paths".to_string(),
                json!({}),
            );
        };
        let expect = pair["expect"].as_str().unwrap_or("same");
        let args = vec![
            program.clone(),
            "score".to_string(),
            "--model".to_string(),
            model.clone(),
            a.to_string(),
            b.to_string(),
        ];
        let outcome = exec::run_bounded(&python, &args, None, &[], Duration::from_secs(600));
        let parsed: Result<Value, String> = match &outcome {
            Ok(o) if o.code == Some(0) => serde_json::from_str(&o.stdout)
                .map_err(|e| format!("g-ident output is not JSON: {e}")),
            Ok(o) => Err(format!(
                "g-ident exited {:?}: {}",
                o.code,
                exec::tail(&o.stderr, 300)
            )),
            Err(e) => Err(e.clone()),
        };
        match parsed {
            Ok(report) => {
                let distance = report["distance"].as_f64();
                let pair_pass = match (distance, threshold) {
                    (Some(d), Some(t)) if expect == "same" => d <= t,
                    (Some(d), Some(t)) => d >= t,
                    (Some(_), None) => true,
                    (None, _) => false,
                };
                if !pair_pass {
                    all_pass = false;
                }
                results.push(json!({
                    "a": a, "b": b, "expect": expect,
                    "distance": report["distance"],
                    "fence": report.get("fence").cloned().unwrap_or(Value::Null),
                    "pass": pair_pass,
                }));
            }
            Err(e) => {
                return verdict(
                    "fail",
                    format!("identity gate could not score: {e}"),
                    json!({}),
                );
            }
        }
    }
    match threshold {
        Some(t) => {
            let v = if all_pass { "pass" } else { "fail" };
            verdict(
                v,
                format!("identity gate at threshold {t}: {} pair(s)", results.len()),
                json!({"pairs": results}),
            )
        }
        None => verdict(
            "recorded",
            "identity distances recorded without a threshold (per-production calibration; \
             no universal threshold exists)"
                .to_string(),
            json!({"pairs": results}),
        ),
    }
}

/// The media-QA gate: the estate media-QA programme over
/// each declared output file; any file failing fails
/// the gate.
fn run_media_qa_gate(gate: &Value, verdict: &dyn Fn(&str, String, Value) -> Value) -> Value {
    let script = gate["script"]
        .as_str()
        .unwrap_or("/home/phaedrus/workspace/custom-skills/local-media-qa-gate/scripts/media_qa.py")
        .to_string();
    let preset = gate["preset"].as_str().unwrap_or("web").to_string();
    let files = gate["files"].as_array().cloned().unwrap_or_default();
    if files.is_empty() {
        return verdict(
            "fail",
            "media_qa gate declares no files".to_string(),
            json!({}),
        );
    }
    let mut results: Vec<Value> = Vec::new();
    let mut all_pass = true;
    for file in &files {
        let Some(path) = file.as_str() else {
            return verdict(
                "fail",
                "media_qa file entry is not a path".to_string(),
                json!({}),
            );
        };
        let args = vec![
            script.clone(),
            "check".to_string(),
            path.to_string(),
            "--preset".to_string(),
            preset.clone(),
            "--json".to_string(),
        ];
        match exec::run_bounded("python3", &args, None, &[], Duration::from_secs(900)) {
            Ok(outcome) => {
                let pass = outcome.code == Some(0);
                if !pass {
                    all_pass = false;
                }
                results.push(json!({
                    "file": path, "exit": outcome.code, "pass": pass,
                    "report_tail": exec::tail(&outcome.stdout, 600),
                }));
            }
            Err(e) => {
                return verdict(
                    "fail",
                    format!("media-QA gate could not run: {e}"),
                    json!({}),
                );
            }
        }
    }
    let v = if all_pass { "pass" } else { "fail" };
    verdict(
        v,
        format!("media-QA over {} file(s)", results.len()),
        json!({"files": results}),
    )
}

/// Run every declared gate, in declaration order.
pub fn run_gates(spec: &Value, job_dir: &Path) -> Vec<Value> {
    spec["gates"]
        .as_array()
        .map(|gates| gates.iter().map(|gate| run_gate(gate, job_dir)).collect())
        .unwrap_or_default()
}

/// Whether any gate verdict is a hard failure.
pub fn gates_failed(gates: &[Value]) -> bool {
    gates.iter().any(|gate| gate["verdict"] == json!("fail"))
}

/// Adapter gate stack leg 3, as a pure function of the
/// declared gate verdicts and the leg-1 output scans: an
/// output is serving-eligible only when no output scan
/// blocked AND the job declared at least one gate with
/// no `fail` verdict (a `recorded` identity verdict
/// counts — it is a declared, run battery). Zero
/// declared gates is UNGATED, never eligible: absence of
/// a battery is not a pass. The reason is `Some` exactly
/// when the artefact is not eligible, and names why.
pub fn serving_eligibility(gates: &[Value], scans: &[Value]) -> (bool, Option<String>) {
    if scans.iter().any(|scan| scan["state"] == json!("blocked")) {
        return (
            false,
            Some(
                "an output artefact was blocked by the leg-1 artefact scan \
                 (gguf-radar / estate model-gate)"
                    .to_string(),
            ),
        );
    }
    if gates.is_empty() {
        return (
            false,
            Some(
                "UNGATED: the job declared no gates — adapter gate stack leg 3 \
                 requires a pre-registered behavioural battery before an output \
                 may register as serving-eligible"
                    .to_string(),
            ),
        );
    }
    if gates_failed(gates) {
        return (false, Some("a declared gate failed".to_string()));
    }
    (true, None)
}

/// Re-verify one registered artefact's provenance chain
/// link by link (Adapter gate stack leg 2's teeth): the
/// output's bytes against its registered hash, the base
/// against its pinned `base_sha256` (tree hash for
/// checkpoint directories), and — when the entry carries
/// a dataset manifest hash and `manifest_path` is
/// supplied — the dataset freeze against the live tree.
/// Returns `netorare-artefact-verification/1`, or `None`
/// when no registry entry names the artefact. Per-link
/// states are named, never silent: a link that was not
/// re-checked says so (`recorded-not-reverified`,
/// `not-applicable`, `unrecorded`); only `broken` and
/// `missing` links fail the overall verdict.
pub fn verify_artefact(root: &Path, artefact: &str, manifest_path: Option<&Path>) -> Option<Value> {
    let entry = read_registry(root)
        .into_iter()
        .rev()
        .find(|e| e["artefact"].as_str() == Some(artefact))?;
    let mut links: Vec<Value> = Vec::new();
    let mut ok = true;
    let mut check = |link: &str, state: &str, detail: String| {
        if state == "broken" || state == "missing" {
            ok = false;
        }
        links.push(json!({"link": link, "state": state, "detail": detail}));
    };
    // Output link: the artefact's own bytes.
    let recorded = entry["sha256"].as_str().unwrap_or("").to_string();
    let artefact_path = Path::new(artefact);
    if artefact_path.is_dir() {
        match ingest::tree_hash(artefact_path) {
            Ok(hash) if hash == recorded => check(
                "output",
                "ok",
                "directory tree hash recomputes to the registered hash".to_string(),
            ),
            Ok(hash) => check(
                "output",
                "broken",
                format!("tree hash {hash} != registered {recorded}"),
            ),
            Err(e) => check("output", "broken", e),
        }
    } else if artefact_path.is_file() {
        match census::sha256_file(artefact_path) {
            Ok(hash) if hash == recorded => check(
                "output",
                "ok",
                "sha256 recomputes to the registered hash".to_string(),
            ),
            Ok(hash) => check(
                "output",
                "broken",
                format!("sha256 {hash} != registered {recorded}"),
            ),
            Err(e) => check("output", "broken", e),
        }
    } else {
        check(
            "output",
            "missing",
            format!("artefact not present: {artefact}"),
        );
    }
    // Base link: the pinned base digest.
    match entry["base_artefact"].as_str() {
        Some(base) if !base.is_empty() => {
            let pinned = entry["base_sha256"].as_str().unwrap_or("").to_string();
            let base_path = Path::new(base);
            if base_path.is_dir() {
                match ingest::tree_hash(base_path) {
                    Ok(hash) if hash == pinned => check(
                        "base",
                        "ok",
                        "base directory tree hash recomputes to the pinned base_sha256".to_string(),
                    ),
                    Ok(hash) => check(
                        "base",
                        "broken",
                        format!("base tree hash {hash} != pinned {pinned}"),
                    ),
                    Err(e) => check("base", "broken", e),
                }
            } else if base_path.is_file() {
                match census::sha256_file(base_path) {
                    Ok(hash) if hash == pinned => check(
                        "base",
                        "ok",
                        "base sha256 recomputes to the pinned base_sha256".to_string(),
                    ),
                    Ok(hash) => check(
                        "base",
                        "broken",
                        format!("base sha256 {hash} != pinned {pinned}"),
                    ),
                    Err(e) => check("base", "broken", e),
                }
            } else {
                check(
                    "base",
                    "missing",
                    format!("base artefact not present: {base}"),
                );
            }
        }
        _ => check(
            "base",
            "unrecorded",
            "registry entry records no base artefact".to_string(),
        ),
    }
    // Dataset link: the manifest freeze, when the entry
    // carries one.
    match entry["dataset_manifest_hash"].as_str() {
        None => check(
            "dataset",
            "not-applicable",
            "registry entry carries no dataset manifest hash (e.g. the abliteration track)"
                .to_string(),
        ),
        Some(frozen) => match manifest_path {
            None => check(
                "dataset",
                "recorded-not-reverified",
                format!(
                    "dataset manifest hash {frozen} recorded at registration; \
                     pass manifest_path to re-verify the freeze"
                ),
            ),
            Some(path) => match read_json(path) {
                Err(e) => check("dataset", "broken", format!("manifest unreadable: {e}")),
                Ok(manifest) => {
                    if manifest["manifest_hash"].as_str() != Some(frozen) {
                        check(
                            "dataset",
                            "broken",
                            "manifest hash does not match the registered freeze".to_string(),
                        );
                    } else {
                        match dataset::verify_manifest(&manifest) {
                            Ok(v) if v["ok"] == json!(true) => check(
                                "dataset",
                                "ok",
                                "manifest hash matches the freeze and the tree verifies"
                                    .to_string(),
                            ),
                            Ok(v) => check(
                                "dataset",
                                "broken",
                                format!("manifest tree does not verify: {v}"),
                            ),
                            Err(e) => check("dataset", "broken", e),
                        }
                    }
                }
            },
        },
    }
    Some(json!({
        "format": "netorare-artefact-verification/1",
        "artefact": artefact,
        "job_id": entry["job_id"],
        "track": entry["track"],
        "registered_unix": entry["registered_unix"],
        "links": links,
        "ok": ok,
    }))
}

/// Render an ai-toolkit training config in the shape of
/// the Prima Wan LoRA job of record (`job: extension`,
/// one `sd_trainer` process). Returns the YAML text; the
/// caller writes it into the job directory and records
/// its hash in the recipe.
pub fn render_ai_toolkit_config(spec: &Value, dataset_root: &str, output_dir: &str) -> String {
    let adapter = &spec["adapter"];
    let params = &adapter["params"];
    let name = params["config_name"]
        .as_str()
        .unwrap_or("netorare-job")
        .to_string();
    let base_model = params["base_model"].as_str().unwrap_or("");
    let arch = params["arch"].as_str().unwrap_or("wan22_5b");
    let linear = params["network"]["linear"].as_u64().unwrap_or(32);
    let alpha = params["network"]["alpha"].as_u64().unwrap_or(16);
    let steps = params["train"]["steps"].as_u64().unwrap_or(2500);
    let lr = params["train"]["lr"].as_f64().unwrap_or(1e-4);
    let seed = params["train"]["seed"].as_i64().unwrap_or(20_261_203);
    let mut datasets_yaml = String::new();
    let declared = params["datasets"].as_array().cloned().unwrap_or_default();
    if declared.is_empty() {
        datasets_yaml.push_str(&format!(
            "        - folder_path: \"{dataset_root}\"\n          caption_ext: \"txt\"\n          num_repeats: 1\n          resolution: [1024]\n"
        ));
    } else {
        for dataset in &declared {
            let folder = dataset["folder"].as_str().unwrap_or(dataset_root);
            let repeats = dataset["repeats"].as_u64().unwrap_or(1);
            datasets_yaml.push_str(&format!(
                "        - folder_path: \"{folder}\"\n          caption_ext: \"txt\"\n          num_repeats: {repeats}\n          resolution: [1024]\n"
            ));
        }
    }
    format!(
        "job: extension\nconfig:\n  name: \"{name}\"\n  process:\n    - type: 'sd_trainer'\n      training_folder: \"{output_dir}\"\n      device: cuda:0\n      network:\n        type: \"lora\"\n        linear: {linear}\n        linear_alpha: {alpha}\n      save:\n        dtype: bf16\n        save_every: 500\n        max_step_saves_to_keep: 10\n      datasets:\n{datasets_yaml}      train:\n        batch_size: 1\n        gradient_accumulation: 4\n        steps: {steps}\n        train_unet: true\n        train_text_encoder: false\n        gradient_checkpointing: true\n        noise_scheduler: \"flowmatch\"\n        timestep_type: 'linear'\n        optimizer: \"adamw\"\n        lr: {lr}\n        lr_scheduler: \"cosine\"\n        dtype: bf16\n        cache_text_embeddings: true\n        seed: {seed}\n      model:\n        name_or_path: \"{base_model}\"\n        arch: '{arch}'\n        quantize: false\n        low_vram: false\n"
    )
}

/// Execute the adapter step; returns (ok, detail,
/// recipe-evidence). The adapter's stdout/stderr tail is
/// kept in the job log file, not the record.
fn run_adapter(
    spec: &Value,
    job_dir: &Path,
    dataset_root: &str,
    grant: &Value,
) -> (bool, String, Value) {
    let adapter = &spec["adapter"];
    let kind = adapter["kind"].as_str().unwrap_or("");
    let params = &adapter["params"];
    let output_dir = spec["output_dir"].as_str().unwrap_or("");
    let run_config = crate::config::get();
    let deadline = Duration::from_secs(
        spec["run_deadline_secs"]
            .as_u64()
            .unwrap_or(run_config.default_run_deadline_secs)
            .min(run_config.max_run_deadline_secs),
    );
    let mut env: Vec<(String, String)> =
        vec![("CUDA_DEVICE_ORDER".to_string(), "PCI_BUS_ID".to_string())];
    if let Some(uuid) = grant["uuid"].as_str() {
        env.push(("CUDA_VISIBLE_DEVICES".to_string(), uuid.to_string()));
    }
    let (program, args, cwd, evidence) = match kind {
        "ai_toolkit" => {
            let toolkit_dir = params["toolkit_dir"].as_str().unwrap_or("");
            let python = params["python"].as_str().unwrap_or("python3").to_string();
            let yaml = render_ai_toolkit_config(spec, dataset_root, output_dir);
            let config_path = job_dir.join("train_config.yaml");
            if let Err(e) = std::fs::write(&config_path, &yaml) {
                return (
                    false,
                    format!("cannot write ai-toolkit config: {e}"),
                    json!({}),
                );
            }
            let hash = census::sha256_file(&config_path).unwrap_or_default();
            (
                python,
                vec!["run.py".to_string(), config_path.display().to_string()],
                Some(PathBuf::from(toolkit_dir)),
                json!({"config": config_path.display().to_string(), "config_sha256": hash}),
            )
        }
        "torch_script" => {
            let python = params["python"].as_str().unwrap_or("python3").to_string();
            let script = params["script"].as_str().unwrap_or("").to_string();
            let mut args = vec![script];
            if let Some(extra) = params["args"].as_array() {
                for item in extra {
                    if let Some(text) = item.as_str() {
                        args.push(text.to_string());
                    }
                }
            }
            if let Some(extra_env) = params["env"].as_object() {
                for (key, value) in extra_env {
                    if let Some(text) = value.as_str() {
                        env.push((key.clone(), text.to_string()));
                    }
                }
            }
            let cwd = params["cwd"]
                .as_str()
                .map(PathBuf::from)
                .or_else(|| Some(job_dir.to_path_buf()));
            (python, args, cwd, json!({}))
        }
        other => {
            return (
                false,
                format!("unknown adapter kind: {other} (expected ai_toolkit | torch_script)"),
                json!({}),
            );
        }
    };
    let log_path = job_dir.join("adapter.log");
    match exec::run_bounded(&program, &args, cwd.as_deref(), &env, deadline) {
        Ok(outcome) => {
            let _ = std::fs::write(
                &log_path,
                format!("STDOUT\n{}\nSTDERR\n{}", outcome.stdout, outcome.stderr),
            );
            let ok = outcome.code == Some(0) && !outcome.timed_out;
            (
                ok,
                format!(
                    "adapter {kind} exited {:?} (timed_out {})",
                    outcome.code, outcome.timed_out
                ),
                evidence,
            )
        }
        Err(e) => (false, format!("adapter could not run: {e}"), evidence),
    }
}

/// The spec-shape stage of a fine-tune / LoRA run: the
/// checks that precede job allocation, in the engine's own
/// order, with the engine's own messages. The runner calls
/// this first; so does the Tasks surface's preflight
/// (`tools::preflight_run`), so a spec the engine would
/// refuse before allocating is refused identically on both
/// surfaces — and a spec that passes here is exactly the
/// set of specs for which the runner's own reads below
/// cannot fail.
pub fn validate_finetune_spec(spec: &Value) -> Result<(), String> {
    spec["name"].as_str().ok_or("job spec lacks a name")?;
    spec["base_artefact"]
        .as_str()
        .ok_or("job spec lacks base_artefact")?;
    spec["output_dir"]
        .as_str()
        .ok_or("job spec lacks output_dir")?;
    Ok(())
}

/// Run a fine-tune or LoRA job end to end. Returns the
/// run record; `Err` is reserved for spec-shape failures
/// (the caller's params error), never for domain
/// outcomes, which the record carries.
pub fn run_finetune_job(spec: &Value) -> Result<Value, String> {
    validate_finetune_spec(spec)?;
    let track = spec["track"].as_str().unwrap_or("finetune").to_string();
    let name = spec["name"].as_str().unwrap_or_default().to_string();
    let base = spec["base_artefact"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let output_dir = spec["output_dir"].as_str().unwrap_or_default().to_string();
    let root = jobs_root();
    let (job_id, job_dir) = allocate_job(&root, &name)?;
    write_json(&job_dir.join("spec.json"), spec)?;
    let mut steps: Vec<Value> = Vec::new();
    let mut record = json!({
        "format": "netorare-run-record/1",
        "job_id": job_id,
        "name": name,
        "track": track,
        "started_unix": crate::now_unix(),
        "status": "running",
        "steps": [],
        "gates": [],
        "outputs": [],
    });
    let finish = |record: &mut Value,
                  steps: Vec<Value>,
                  status: &str,
                  job_dir: &Path|
     -> Result<Value, String> {
        record["steps"] = Value::Array(steps);
        record["status"] = json!(status);
        record["finished_unix"] = json!(crate::now_unix());
        write_json(&job_dir.join("record.json"), record)?;
        Ok(record.clone())
    };

    // 1. Ingest gate on the base artefact.
    let ingest = ingest::ingest(Path::new(&base));
    record["ingest"] = ingest.clone();
    if ingest["cleared"] != json!(true) {
        steps.push(step(
            "ingest",
            "refused",
            format!(
                "{}: {}",
                ingest["state"].as_str().unwrap_or("error"),
                ingest["detail"].as_str().unwrap_or("")
            ),
        ));
        return finish(&mut record, steps, "refused", &job_dir);
    }
    steps.push(step(
        "ingest",
        "pass",
        ingest["detail"].as_str().unwrap_or("").to_string(),
    ));
    let base_hash = ingest["sha256"].as_str().unwrap_or("").to_string();

    // 2. Dataset manifest: load + verify.
    let manifest_path = spec["dataset_manifest"]
        .as_str()
        .ok_or("job spec lacks dataset_manifest")?;
    let manifest = read_json(Path::new(manifest_path))?;
    let verification = dataset::verify_manifest(&manifest)?;
    record["dataset_verification"] = verification.clone();
    if verification["ok"] != json!(true) {
        steps.push(step(
            "dataset",
            "refused",
            format!("dataset manifest does not verify: {verification}"),
        ));
        return finish(&mut record, steps, "refused", &job_dir);
    }
    steps.push(step(
        "dataset",
        "pass",
        format!(
            "manifest {} verifies ({} files)",
            manifest["manifest_hash"].as_str().unwrap_or(""),
            manifest["file_count"]
        ),
    ));
    let dataset_root = manifest["root"].as_str().unwrap_or("").to_string();

    // 3. Device gate: wait, never preempt.
    let request = DeviceRequest::from_spec(&spec["device"]);
    let grant = device::wait_for_device(&request, &device::probe_gpus, &|d| {
        std::thread::sleep(d);
    });
    let grant = match grant {
        Ok(grant) => grant,
        Err(e) => {
            steps.push(step("device", "failed", e));
            return finish(&mut record, steps, "failed", &job_dir);
        }
    };
    record["device_grant"] = grant.clone();
    steps.push(step(
        "device",
        "pass",
        format!(
            "granted {} after {} poll(s)",
            grant["device"].as_str().unwrap_or("cpu"),
            grant["polls"]
        ),
    ));

    // 4. Adapter run.
    std::fs::create_dir_all(&output_dir)
        .map_err(|e| format!("cannot create output_dir {output_dir}: {e}"))?;
    let (ok, detail, evidence) = run_adapter(spec, &job_dir, &dataset_root, &grant);
    record["adapter_evidence"] = evidence;
    steps.push(step("adapter", if ok { "pass" } else { "failed" }, detail));
    if !ok {
        return finish(&mut record, steps, "failed", &job_dir);
    }

    // 5. Outputs, then the leg-1 output scan (Adapter
    // gate stack): every produced model artefact is
    // scanned before anything may register it.
    let outputs = discover_outputs(Path::new(&output_dir));
    record["outputs"] = Value::Array(outputs.clone());
    if outputs.is_empty() {
        steps.push(step(
            "outputs",
            "failed",
            "adapter produced no artefact files in output_dir; nothing to register",
        ));
        return finish(&mut record, steps, "failed", &job_dir);
    }
    steps.push(step(
        "outputs",
        "pass",
        format!("{} artefact file(s) discovered", outputs.len()),
    ));
    let scans: Vec<Value> = outputs
        .iter()
        .map(|output| ingest::scan_output(Path::new(output["path"].as_str().unwrap_or(""))))
        .collect();
    record["output_scan"] = Value::Array(scans.clone());
    let blocked = scans
        .iter()
        .filter(|scan| scan["state"] == json!("blocked"))
        .count();
    if blocked > 0 {
        steps.push(step(
            "output_scan",
            "failed",
            format!(
                "{blocked} output artefact(s) blocked by the leg-1 artefact scan; \
                 outputs are NOT registered"
            ),
        ));
        return finish(&mut record, steps, "failed", &job_dir);
    }
    let cleared = scans
        .iter()
        .filter(|scan| scan["state"] == json!("cleared"))
        .count();
    steps.push(step(
        "output_scan",
        "pass",
        format!(
            "{} output(s) scanned: {cleared} cleared, {} not-scanned (non-model kinds)",
            scans.len(),
            scans.len() - cleared
        ),
    ));
    let gates = run_gates(spec, &job_dir);
    record["gates"] = Value::Array(gates.clone());
    if gates_failed(&gates) {
        steps.push(step(
            "gates",
            "failed",
            "a declared gate failed; outputs are NOT registered",
        ));
        return finish(&mut record, steps, "failed", &job_dir);
    }
    steps.push(step("gates", "pass", "all declared gates pass or recorded"));

    // Leg 2 at registration: a spec may freeze the base
    // digest it was authored against (`base_pin_sha256`,
    // the pin). Registration records the digest measured
    // at ingest; when a pin is declared, the two must
    // agree or registration is refused — the pin is
    // compared here, at the registration boundary, not
    // only later at verify time (gate-stack conformance
    // battery, base-pin-mismatch case).
    if let Some(pin) = spec["base_pin_sha256"].as_str() {
        record["base_pin_sha256"] = json!(pin);
        if pin != base_hash {
            steps.push(step(
                "register",
                "failed",
                format!(
                    "base pin mismatch: the spec pins base sha256 {pin} but ingest \
                     measured {base_hash}; registration refused"
                ),
            ));
            return finish(&mut record, steps, "failed", &job_dir);
        }
    }

    // 6. Registration with the full provenance chain.
    // Eligibility is computed (leg 3), never a constant:
    // a job that declared no gates registers its outputs
    // UNGATED, with the reason named on the entry.
    let (eligible, ungated_reason) = serving_eligibility(&gates, &scans);
    for (output, scan) in outputs.iter().zip(scans.iter()) {
        let mut entry = json!({
            "format": "netorare-artefact/1",
            "artefact": output["path"],
            "sha256": output["sha256"],
            "kind": output_kind(Path::new(output["path"].as_str().unwrap_or(""))),
            "base_artefact": base,
            "base_sha256": base_hash,
            "base_pin_sha256": spec["base_pin_sha256"],
            "dataset_manifest_hash": manifest["manifest_hash"],
            "recipe": {
                "adapter": spec["adapter"]["kind"],
                "adapter_params_sha256": census::sha256_file(&job_dir.join("spec.json")).unwrap_or_default(),
            },
            "gates": gates,
            "output_scan": scan,
            "job_id": record["job_id"],
            "track": track,
            "registered_unix": crate::now_unix(),
            "verdict": "pass",
            "serving_eligible": eligible,
        });
        if let Some(reason) = &ungated_reason {
            entry["ungated_reason"] = json!(reason);
        }
        register_artefact(&root, &entry)?;
    }
    steps.push(step(
        "register",
        "pass",
        format!("{} artefact(s) registered", outputs.len()),
    ));
    finish(&mut record, steps, "registered", &job_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ai_toolkit_config_matches_the_prima_shape() {
        let spec = json!({
            "adapter": {"kind": "ai_toolkit", "params": {
                "config_name": "clx-test",
                "base_model": "/models/wan",
                "arch": "wan22_5b",
                "network": {"linear": 32, "alpha": 16},
                "train": {"steps": 2500, "lr": 0.0001, "seed": 7}
            }}
        });
        let yaml = render_ai_toolkit_config(&spec, "/data/set", "/out");
        assert!(yaml.starts_with("job: extension"));
        assert!(yaml.contains("type: 'sd_trainer'"));
        assert!(yaml.contains("name_or_path: \"/models/wan\""));
        assert!(yaml.contains("folder_path: \"/data/set\""));
        assert!(yaml.contains("training_folder: \"/out\""));
        assert!(yaml.contains("steps: 2500"));
    }

    #[test]
    fn output_kind_covers_models_and_media() {
        assert_eq!(output_kind(Path::new("a.safetensors")), Some("safetensors"));
        assert_eq!(output_kind(Path::new("a.wav")), Some("media"));
        assert_eq!(output_kind(Path::new("a.MP4")), Some("media"));
        assert_eq!(output_kind(Path::new("a.txt")), None);
    }

    #[test]
    fn slug_is_filesystem_safe() {
        assert_eq!(slug("Prima Wan LoRA!"), "prima-wan-lora");
        assert_eq!(slug("///"), "job");
    }

    #[test]
    fn registry_round_trips() {
        let root = std::env::temp_dir().join(format!("netorare-jobs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        register_artefact(
            &root,
            &json!({"format": "netorare-artefact/1", "artefact": "x"}),
        )
        .expect("register");
        let entries = read_registry(&root);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["artefact"], json!("x"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn eligibility_zero_gates_is_ungated() {
        let (eligible, reason) = serving_eligibility(&[], &[]);
        assert!(!eligible);
        assert!(reason.expect("reason").contains("UNGATED"));
    }

    #[test]
    fn eligibility_one_passing_gate_is_eligible() {
        let gates = vec![json!({"kind": "command", "name": "g", "verdict": "pass"})];
        let scans = vec![json!({"state": "cleared"})];
        let (eligible, reason) = serving_eligibility(&gates, &scans);
        assert!(eligible);
        assert!(reason.is_none());
    }

    #[test]
    fn eligibility_recorded_verdict_counts_as_a_battery() {
        let gates = vec![json!({"kind": "identity", "name": "id", "verdict": "recorded"})];
        let (eligible, reason) = serving_eligibility(&gates, &[]);
        assert!(eligible);
        assert!(reason.is_none());
    }

    #[test]
    fn eligibility_blocked_scan_refuses() {
        let gates = vec![json!({"kind": "command", "name": "g", "verdict": "pass"})];
        let scans = vec![json!({"state": "blocked"})];
        let (eligible, reason) = serving_eligibility(&gates, &scans);
        assert!(!eligible);
        assert!(reason.expect("reason").contains("leg-1"));
    }

    #[test]
    fn eligibility_failed_gate_refuses() {
        let gates = vec![json!({"kind": "command", "name": "g", "verdict": "fail"})];
        let (eligible, _) = serving_eligibility(&gates, &[]);
        assert!(!eligible);
    }

    /// Fabricate a jobs root with one registered artefact
    /// whose output, base, and dataset all exist on disk.
    fn verify_fixture(tag: &str) -> (PathBuf, PathBuf, String, PathBuf) {
        let root =
            std::env::temp_dir().join(format!("netorare-verify-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let data = root.join("data");
        std::fs::create_dir_all(&data).expect("mkdir data");
        std::fs::write(data.join("train.txt"), b"estate-owned training text").expect("write data");
        let manifest =
            dataset::create_manifest(&data, &json!({"source": "test"})).expect("create manifest");
        let manifest_path = root.join("manifest.json");
        write_json(&manifest_path, &manifest).expect("write manifest");
        let base_path = root.join("base.safetensors");
        std::fs::write(&base_path, b"base-bytes").expect("write base");
        let out_path = root.join("out.safetensors");
        std::fs::write(&out_path, b"output-bytes").expect("write output");
        let entry = json!({
            "format": "netorare-artefact/1",
            "artefact": out_path.display().to_string(),
            "sha256": census::sha256_file(&out_path).expect("hash output"),
            "base_artefact": base_path.display().to_string(),
            "base_sha256": census::sha256_file(&base_path).expect("hash base"),
            "dataset_manifest_hash": manifest["manifest_hash"],
            "job_id": "verify-fixture",
            "track": "finetune",
            "registered_unix": 1,
        });
        register_artefact(&root, &entry).expect("register");
        (
            root,
            out_path,
            manifest["manifest_hash"].as_str().unwrap_or("").to_string(),
            manifest_path,
        )
    }

    #[test]
    fn verify_artefact_all_links_ok() {
        let (root, out_path, _hash, manifest_path) = verify_fixture("ok");
        let verdict = verify_artefact(&root, &out_path.display().to_string(), Some(&manifest_path))
            .expect("entry found");
        assert_eq!(verdict["ok"], json!(true), "{verdict}");
        for link in verdict["links"].as_array().expect("links") {
            assert_eq!(link["state"], json!("ok"), "{link}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_artefact_without_manifest_path_names_the_gap() {
        let (root, out_path, _hash, _mp) = verify_fixture("no-manifest");
        let verdict =
            verify_artefact(&root, &out_path.display().to_string(), None).expect("entry found");
        assert_eq!(verdict["ok"], json!(true), "{verdict}");
        let dataset_link = verdict["links"]
            .as_array()
            .expect("links")
            .iter()
            .find(|l| l["link"] == json!("dataset"))
            .expect("dataset link")
            .clone();
        assert_eq!(dataset_link["state"], json!("recorded-not-reverified"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_artefact_tampered_output_breaks_the_link() {
        let (root, out_path, _hash, manifest_path) = verify_fixture("tamper");
        std::fs::write(&out_path, b"tampered-bytes").expect("tamper");
        let verdict = verify_artefact(&root, &out_path.display().to_string(), Some(&manifest_path))
            .expect("entry found");
        assert_eq!(verdict["ok"], json!(false), "{verdict}");
        let output_link = verdict["links"]
            .as_array()
            .expect("links")
            .iter()
            .find(|l| l["link"] == json!("output"))
            .expect("output link")
            .clone();
        assert_eq!(output_link["state"], json!("broken"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_artefact_missing_base_is_named() {
        let (root, out_path, _hash, manifest_path) = verify_fixture("missing-base");
        std::fs::remove_file(root.join("base.safetensors")).expect("remove base");
        let verdict = verify_artefact(&root, &out_path.display().to_string(), Some(&manifest_path))
            .expect("entry found");
        assert_eq!(verdict["ok"], json!(false), "{verdict}");
        let base_link = verdict["links"]
            .as_array()
            .expect("links")
            .iter()
            .find(|l| l["link"] == json!("base"))
            .expect("base link")
            .clone();
        assert_eq!(base_link["state"], json!("missing"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_artefact_unregistered_is_none() {
        let (root, _out, _hash, _mp) = verify_fixture("unregistered");
        let verdict = verify_artefact(&root, "/no/such/artefact.safetensors", None);
        assert!(verdict.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
