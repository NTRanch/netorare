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

/// Default adapter/gate deadlines.
const DEFAULT_RUN_DEADLINE_SECS: u64 = 3600;
const MAX_RUN_DEADLINE_SECS: u64 = 86_400;

/// The jobs root for this process.
pub fn jobs_root() -> PathBuf {
    if let Ok(dir) = std::env::var("NETORARE_JOBS_DIR") {
        return PathBuf::from(dir);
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
    let deadline = Duration::from_secs(
        spec["run_deadline_secs"]
            .as_u64()
            .unwrap_or(DEFAULT_RUN_DEADLINE_SECS)
            .min(MAX_RUN_DEADLINE_SECS),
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

/// Run a fine-tune or LoRA job end to end. Returns the
/// run record; `Err` is reserved for spec-shape failures
/// (the caller's params error), never for domain
/// outcomes, which the record carries.
pub fn run_finetune_job(spec: &Value) -> Result<Value, String> {
    let track = spec["track"].as_str().unwrap_or("finetune").to_string();
    let name = spec["name"]
        .as_str()
        .ok_or("job spec lacks a name")?
        .to_string();
    let base = spec["base_artefact"]
        .as_str()
        .ok_or("job spec lacks base_artefact")?
        .to_string();
    let output_dir = spec["output_dir"]
        .as_str()
        .ok_or("job spec lacks output_dir")?
        .to_string();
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

    // 5. Outputs + gates.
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

    // 6. Registration with the full provenance chain.
    for output in &outputs {
        let entry = json!({
            "format": "netorare-artefact/1",
            "artefact": output["path"],
            "sha256": output["sha256"],
            "kind": output_kind(Path::new(output["path"].as_str().unwrap_or(""))),
            "base_artefact": base,
            "base_sha256": base_hash,
            "dataset_manifest_hash": manifest["manifest_hash"],
            "recipe": {
                "adapter": spec["adapter"]["kind"],
                "adapter_params_sha256": census::sha256_file(&job_dir.join("spec.json")).unwrap_or_default(),
            },
            "gates": gates,
            "job_id": record["job_id"],
            "track": track,
            "registered_unix": crate::now_unix(),
            "verdict": "pass",
            "serving_eligible": true,
        });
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
}
