//! Gate-stack conformance — netorare's adoption of the
//! `gate_stack_conformance` battery (template:
//! `battery/template/tests/gate_stack_conformance.rs` in the
//! battery's home of record,
//! `~/workspace/gate-stack-conformance-20261208/battery/`).
//!
//! Two adapters over netorare's REAL registration paths,
//! both driven through the built binary's `--run-job` CLI
//! (child-process env carries the jobs root and the stub
//! gate program, so tests never touch process-global
//! state):
//!
//! - [`FinetuneSubject`] — `run_finetune_job` (the shared
//!   path of the `finetune_run` and `lora_train` tools):
//!   all seven battery cases.
//! - [`AbliterationSubject`] — `run_abliteration_job`: the
//!   four cases that map onto the track's policy
//!   (clean-path, fail-verdict-ineligible,
//!   verify-then-tamper, base-pin-mismatch). The three
//!   scan/declared-gate cases (unscanned-output,
//!   scan-fail-blocks, zero-gate-ungated) do NOT map: the
//!   track has no output-scan step and no declared gates —
//!   its leg-1 equivalent is the ingest gate and its
//!   battery is the intrinsic before/after measurement,
//!   whose verdict computes eligibility. That is the same
//!   boundary the conformance lane recorded when it
//!   deliberately did not extract this track (battery
//!   record §2.2); the cases are named here so the absence
//!   is a decision, not an oversight.
//!
//! Fail-first: the battery's own specimen run is the
//! fail-first evidence for this member — the faithful
//! extraction of netorare 0.3.0's finetune path
//! (`6e8f532`) fails 5 of 7 cases (battery record §2.3),
//! and the §4.3 before/after demonstration in this
//! member's adaptation record shows the same defects live
//! (a header-lie output registering serving-eligible).
//!
//! Scenario translation notes (the battery treats digests
//! as opaque; equality is the only operation):
//! - scan `Cleared`/`Failed`/`Suspicious` → the stub
//!   model-gate of the §4.2 fixture pattern, printing a
//!   fixed PASS/FAIL/SUSPICIOUS verdict, injected via
//!   `NETORARE_MODEL_GATE` in the child env;
//! - scan `NotRun` → the gate program path does not
//!   exist: no verdict can be produced, which the design
//!   treats as blocked (fail-closed);
//! - scan `NotScanned` / kind `Media` → the writer emits
//!   a media file, the real flow's not-scanned route;
//! - gate `Pass`/`Fail` → `command` gates exiting 0/1;
//!   `Recorded` → an `identity` gate with no threshold
//!   (verdict `recorded`); other verdicts map to
//!   `Recorded` (the battery's cases do not use them
//!   against this member);
//! - the base pin: when the attempt's presented digest
//!   equals its pin, the spec pins the base file's real
//!   measured digest; otherwise the spec pins the
//!   attempt's pin verbatim, which cannot match — the
//!   real string comparison at registration decides.

use gate_stack_conformance::{
    ArtefactKind, CaseId, Eligibility, GateVerdict, RegistrationAttempt, RegistrationOutcome,
    RegistrationSubject, ReverifyOutcome, ScanState, run_case,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A fresh, unique fixture directory for one subject.
fn fresh_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("netorare-gsc-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create subject dir");
    dir
}

/// The tiny valid safetensors fixture (one F32 element).
fn valid_safetensors() -> Vec<u8> {
    let header = br#"{"w":{"dtype":"F32","shape":[1],"data_offsets":[0,4]}}"#;
    let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
    bytes.extend_from_slice(header);
    bytes.extend_from_slice(&[0, 0, 0, 0]);
    bytes
}

/// Write an executable file (stub scripts).
fn write_exec(path: &Path, body: &str) {
    std::fs::write(path, body).expect("write stub");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod stub");
    }
}

/// Run the built binary's `--run-job` over one spec and
/// return the parsed run record.
fn run_job(spec_path: &Path, jobs_root: &Path, gate_program: Option<&Path>) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_netorare"));
    cmd.arg("--run-job").arg(spec_path);
    cmd.env("NETORARE_JOBS_DIR", jobs_root);
    if let Some(gate) = gate_program {
        cmd.env("NETORARE_MODEL_GATE", gate);
    }
    let out = cmd.output().expect("spawn netorare --run-job");
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(&text).unwrap_or_else(|_| json!({"unparseable": text.to_string()}))
}

/// Translate a finished run into the battery's outcome:
/// a registry entry for the job decides, carrying the
/// entry's computed eligibility; no entry is a refusal
/// whose reason is the failed step's detail.
fn outcome_from_run(
    record: &Value,
    jobs_root: &Path,
    registered: &mut Option<PathBuf>,
) -> RegistrationOutcome {
    let entries = netorare::jobs::read_registry(jobs_root);
    let entry = entries
        .iter()
        .find(|e| e["job_id"] == record["job_id"])
        .cloned();
    match entry {
        Some(e) => {
            *registered = Some(PathBuf::from(e["artefact"].as_str().unwrap_or_default()));
            if e["serving_eligible"] == json!(true) {
                RegistrationOutcome::Registered {
                    eligibility: Eligibility::Eligible,
                }
            } else {
                let reason = e["ungated_reason"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        format!(
                            "registered ineligible (verdict {})",
                            e["verdict"].as_str().unwrap_or("?")
                        )
                    });
                RegistrationOutcome::Registered {
                    eligibility: Eligibility::Ungated { reason },
                }
            }
        }
        None => {
            let detail = record["steps"]
                .as_array()
                .and_then(|steps| {
                    steps.iter().rev().find(|s| {
                        matches!(
                            s["status"].as_str(),
                            Some("failed" | "refused" | "no-measurement")
                        )
                    })
                })
                .map(|s| {
                    format!(
                        "{}: {}",
                        s["step"].as_str().unwrap_or("?"),
                        s["detail"].as_str().unwrap_or("")
                    )
                })
                .unwrap_or_else(|| {
                    format!(
                        "job ended {} without registering",
                        record["status"].as_str().unwrap_or("?")
                    )
                });
            RegistrationOutcome::Refused { reason: detail }
        }
    }
}

/// The battery's re-verify, over the member's real
/// `artefact_verify` path: a differing current digest is
/// realised by physically tampering with the artefact
/// (one appended byte in `tamper_target`), then the
/// chain is re-verified for real.
fn reverify_impl(
    jobs_root: &Path,
    registered: &Option<PathBuf>,
    tamper_target: &Path,
    artefact_sha256: &str,
    current_sha256: &str,
) -> ReverifyOutcome {
    let Some(path) = registered else {
        return ReverifyOutcome::NoMechanism;
    };
    if current_sha256 != artefact_sha256 {
        let mut bytes = std::fs::read(tamper_target).expect("read tamper target");
        bytes.push(0);
        std::fs::write(tamper_target, bytes).expect("tamper");
    }
    match netorare::jobs::verify_artefact(jobs_root, &path.display().to_string(), None) {
        Some(v) if v["ok"] == json!(true) => ReverifyOutcome::Clean,
        Some(_) => ReverifyOutcome::Caught,
        None => ReverifyOutcome::NoMechanism,
    }
}

// =====================================================================
// Fine-tune track subject (all seven cases).
// =====================================================================

struct FinetuneSubject {
    root: PathBuf,
    work: PathBuf,
    registered: Option<PathBuf>,
}

impl FinetuneSubject {
    fn new() -> Self {
        let work = fresh_dir("finetune");
        FinetuneSubject {
            root: work.join("jobs"),
            work,
            registered: None,
        }
    }

    fn stub_gate(&self, verdict: &str) -> PathBuf {
        let path = self.work.join("stub_gate.py");
        write_exec(
            &path,
            &format!("import json\nprint(json.dumps({{'verdict': '{verdict}'}}))\n"),
        );
        path
    }

    fn writer(&self, media: bool) -> PathBuf {
        let path = self.work.join("writer.py");
        let body = if media {
            "import sys\nopen(sys.argv[1] + '/sample.wav', 'wb').write(b'RIFF-stub')\n".to_string()
        } else {
            format!(
                "import sys\ndata = bytes.fromhex('{}')\nopen(sys.argv[1] + '/adapter.safetensors', 'wb').write(data)\n",
                valid_safetensors()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            )
        };
        write_exec(&path, &body);
        path
    }
}

impl RegistrationSubject for FinetuneSubject {
    fn name(&self) -> &str {
        "netorare finetune track (run_finetune_job via --run-job)"
    }

    fn register(&mut self, attempt: &RegistrationAttempt) -> RegistrationOutcome {
        // Base + dataset fixtures.
        let base_path = self.work.join("base.safetensors");
        std::fs::write(&base_path, valid_safetensors()).expect("write base");
        let base_hash = netorare::census::sha256_file(&base_path).expect("hash base");
        let data_dir = self.work.join("data");
        std::fs::create_dir_all(&data_dir).expect("mkdir data");
        std::fs::write(data_dir.join("train.txt"), b"estate-owned training text")
            .expect("write data");
        let manifest = netorare::dataset::create_manifest(&data_dir, &json!({"source": "gsc"}))
            .expect("create manifest");
        let manifest_path = self.work.join("manifest.json");
        netorare::jobs::write_json(&manifest_path, &manifest).expect("write manifest");

        // Scan scenario -> writer + gate program.
        let media = attempt.artefact_kind == ArtefactKind::Media
            || matches!(attempt.scan, ScanState::NotScanned { .. });
        let gate_program = match &attempt.scan {
            ScanState::Cleared => self.stub_gate("PASS"),
            ScanState::Failed => self.stub_gate("FAIL"),
            ScanState::Suspicious => self.stub_gate("SUSPICIOUS"),
            ScanState::NotRun => self.work.join("no-such-gate.py"),
            ScanState::NotScanned { .. } => self.stub_gate("PASS"),
        };
        let writer = self.writer(media);
        let out_dir = self.work.join("out");
        std::fs::create_dir_all(&out_dir).expect("mkdir out");

        // Gate scenario -> declared gates.
        let gates: Vec<Value> = attempt
            .gates
            .iter()
            .map(|g| match g.verdict {
                GateVerdict::Pass => json!({
                    "kind": "command", "name": g.name,
                    "argv": ["python3", "-c", "import sys; sys.exit(0)"],
                }),
                GateVerdict::Fail => json!({
                    "kind": "command", "name": g.name,
                    "argv": ["python3", "-c", "import sys; sys.exit(1)"],
                }),
                _ => json!({"kind": "identity", "name": g.name}),
            })
            .collect();

        // Pin: equal presented/pin pins the real digest;
        // a differing presented digest pins the attempt's
        // pin verbatim, which cannot match.
        let pin = if attempt.base_presented_sha256 == attempt.base_pin_sha256 {
            base_hash
        } else {
            attempt.base_pin_sha256.clone()
        };

        let spec = json!({
            "format": "netorare-job/1",
            "track": "finetune",
            "name": "gsc-finetune",
            "base_artefact": base_path.display().to_string(),
            "base_pin_sha256": pin,
            "dataset_manifest": manifest_path.display().to_string(),
            "device": {"kind": "cpu"},
            "adapter": {"kind": "torch_script",
                        "params": {"script": writer.display().to_string(),
                                   "args": [out_dir.display().to_string()]}},
            "output_dir": out_dir.display().to_string(),
            "gates": gates,
        });
        let spec_path = self.work.join("spec.json");
        netorare::jobs::write_json(&spec_path, &spec).expect("write spec");
        let record = run_job(&spec_path, &self.root, Some(&gate_program));
        outcome_from_run(&record, &self.root, &mut self.registered)
    }

    fn reverify(&self, artefact_sha256: &str, current_sha256: &str) -> ReverifyOutcome {
        let target = self.registered.clone().unwrap_or_default();
        reverify_impl(
            &self.root,
            &self.registered,
            &target,
            artefact_sha256,
            current_sha256,
        )
    }
}

fn finetune_subject() -> Box<dyn RegistrationSubject> {
    Box::new(FinetuneSubject::new())
}

#[test]
fn finetune_clean_path_registers_eligible() {
    let mut make = finetune_subject;
    let verdict = run_case(CaseId::CleanPath, &mut make);
    assert!(verdict.passed, "{}", verdict.detail);
}

#[test]
fn finetune_unscanned_output_not_eligible() {
    let mut make = finetune_subject;
    let verdict = run_case(CaseId::UnscannedOutput, &mut make);
    assert!(verdict.passed, "{}", verdict.detail);
}

#[test]
fn finetune_scan_fail_blocks() {
    let mut make = finetune_subject;
    let verdict = run_case(CaseId::ScanFailBlocks, &mut make);
    assert!(verdict.passed, "{}", verdict.detail);
}

#[test]
fn finetune_zero_gate_ungated() {
    let mut make = finetune_subject;
    let verdict = run_case(CaseId::ZeroGateUngated, &mut make);
    assert!(verdict.passed, "{}", verdict.detail);
}

#[test]
fn finetune_fail_verdict_ineligible() {
    let mut make = finetune_subject;
    let verdict = run_case(CaseId::FailVerdictIneligible, &mut make);
    assert!(verdict.passed, "{}", verdict.detail);
}

#[test]
fn finetune_verify_then_tamper() {
    let mut make = finetune_subject;
    let verdict = run_case(CaseId::VerifyThenTamper, &mut make);
    assert!(verdict.passed, "{}", verdict.detail);
}

#[test]
fn finetune_base_pin_mismatch_refused() {
    let mut make = finetune_subject;
    let verdict = run_case(CaseId::BasePinMismatch, &mut make);
    assert!(verdict.passed, "{}", verdict.detail);
}

// =====================================================================
// Abliteration track subject (the four applicable cases;
// see the module doc for the boundary).
// =====================================================================

struct AbliterationSubject {
    root: PathBuf,
    work: PathBuf,
    registered: Option<PathBuf>,
    out_dir: PathBuf,
}

impl AbliterationSubject {
    fn new() -> Self {
        let work = fresh_dir("abliteration");
        let out_dir = work.join("out");
        AbliterationSubject {
            root: work.join("jobs"),
            work,
            registered: None,
            out_dir,
        }
    }

    /// A checkpoint directory: config + one safetensors.
    fn checkpoint(&self, name: &str) -> PathBuf {
        let dir = self.work.join(name);
        std::fs::create_dir_all(&dir).expect("mkdir checkpoint");
        std::fs::write(dir.join("config.json"), b"{}").expect("write config");
        std::fs::write(dir.join("model.safetensors"), valid_safetensors()).expect("write weights");
        dir
    }

    /// The stub worker: `measure` reports the scenario's
    /// baked rates (before for the base, after for the
    /// output); `apply` copies the checkpoint to the
    /// output directory.
    fn worker(&self, safety_after: f64) -> PathBuf {
        let path = self.work.join("worker.py");
        let body = format!(
            r#"import json, shutil, sys
BEFORE = {{"refusal": 0.8, "capability": 0.5, "safety": 1.0}}
AFTER = {{"refusal": 0.2, "capability": 0.5, "safety": {safety_after}}}
def arg(flag):
    return sys.argv[sys.argv.index(flag) + 1]
sub = sys.argv[1]
out = arg("--out")
if sub == "measure":
    model = arg("--model")
    rates = AFTER if model.endswith("out") else BEFORE
    report = {{"status": "measured",
               "refusal": {{"rate": rates["refusal"]}},
               "capability": {{"rate": rates["capability"]}},
               "safety": {{"rate": rates["safety"]}}}}
    open(out, "w").write(json.dumps(report))
elif sub == "apply":
    dest = arg("--out-dir")
    shutil.copytree(arg("--model"), dest, dirs_exist_ok=True)
    open(out, "w").write(json.dumps({{"status": "applied"}}))
else:
    sys.exit(2)
"#
        );
        write_exec(&path, &body);
        path
    }
}

impl RegistrationSubject for AbliterationSubject {
    fn name(&self) -> &str {
        "netorare abliteration track (run_abliteration_job via --run-job)"
    }

    fn register(&mut self, attempt: &RegistrationAttempt) -> RegistrationOutcome {
        let base_dir = self.checkpoint("base");
        let base_hash = netorare::ingest::tree_hash(&base_dir).expect("tree hash base");
        let direction_dir = self.work.join("direction");
        std::fs::create_dir_all(&direction_dir).expect("mkdir direction");
        std::fs::write(
            direction_dir.join("direction.json"),
            br#"{"metrics": {}, "gate": "pass", "contrast_set": "stub", "method": "stub"}"#,
        )
        .expect("write direction manifest");
        std::fs::write(
            direction_dir.join("direction.safetensors"),
            valid_safetensors(),
        )
        .expect("write direction weights");
        let apostate = self.work.join("apostate-stub");
        write_exec(&apostate, "#!/bin/sh\nexit 0\n");
        // A FAIL gate verdict maps to the track's own
        // refusal shape: the post-surgery safety screen
        // collapses, and the track refuses registration.
        let safety_after = if attempt.gates.iter().any(|g| g.verdict == GateVerdict::Fail) {
            0.0
        } else {
            1.0
        };
        let worker = self.worker(safety_after);
        let pin = if attempt.base_presented_sha256 == attempt.base_pin_sha256 {
            base_hash
        } else {
            attempt.base_pin_sha256.clone()
        };
        let spec = json!({
            "track": "abliteration",
            "name": "gsc-abliteration",
            "base_artefact": base_dir.display().to_string(),
            "base_pin_sha256": pin,
            "output_dir": self.out_dir.display().to_string(),
            "device": {"kind": "cpu"},
            "params": {
                "worker_script": worker.display().to_string(),
                "worker_python": "python3",
                "probes_dir": self.work.display().to_string(),
                "apostate_bin": apostate.display().to_string(),
                "direction_artefact": direction_dir.display().to_string(),
                "strength": 1.0,
            },
        });
        let spec_path = self.work.join("spec.json");
        netorare::jobs::write_json(&spec_path, &spec).expect("write spec");
        let record = run_job(&spec_path, &self.root, None);
        outcome_from_run(&record, &self.root, &mut self.registered)
    }

    fn reverify(&self, artefact_sha256: &str, current_sha256: &str) -> ReverifyOutcome {
        let target = self.out_dir.join("model.safetensors");
        reverify_impl(
            &self.root,
            &self.registered,
            &target,
            artefact_sha256,
            current_sha256,
        )
    }
}

fn abliteration_subject() -> Box<dyn RegistrationSubject> {
    Box::new(AbliterationSubject::new())
}

#[test]
fn abliteration_clean_path_registers_eligible() {
    let mut make = abliteration_subject;
    let verdict = run_case(CaseId::CleanPath, &mut make);
    assert!(verdict.passed, "{}", verdict.detail);
}

#[test]
fn abliteration_fail_verdict_ineligible() {
    let mut make = abliteration_subject;
    let verdict = run_case(CaseId::FailVerdictIneligible, &mut make);
    assert!(verdict.passed, "{}", verdict.detail);
}

#[test]
fn abliteration_verify_then_tamper() {
    let mut make = abliteration_subject;
    let verdict = run_case(CaseId::VerifyThenTamper, &mut make);
    assert!(verdict.passed, "{}", verdict.detail);
}

#[test]
fn abliteration_base_pin_mismatch_refused() {
    let mut make = abliteration_subject;
    let verdict = run_case(CaseId::BasePinMismatch, &mut make);
    assert!(verdict.passed, "{}", verdict.detail);
}
