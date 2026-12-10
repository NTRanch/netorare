//! Tool implementations.
//!
//! Posture, stated plainly: the read-only census and
//! plan tools are live, and — since the tracks build —
//! so are the runs. `finetune_run`, `lora_train`, and
//! `abliteration_run` execute real jobs through the
//! track engine (`jobs` / `abliteration`): ingest gate,
//! dataset verification, device wait, adapter run,
//! declared gates, provenance registration. What has not
//! landed stays a typed refusal naming its gate — the
//! surface never pretends.
//!
//! Failure taxonomy (fleet-wide): params failures return
//! as protocol errors (`-32602`); domain failures return
//! as `isError` content carrying the stable code as
//! compact JSON.

use std::path::Path;

use serde_json::{Value, json};

use crate::census;

/// One tool failure: a stable code, a message, and
/// whether it is a params failure (protocol error) or a
/// domain failure (`isError` content).
#[derive(Debug)]
pub struct Failure {
    pub code: &'static str,
    pub message: String,
    pub is_params: bool,
}

fn params(message: impl Into<String>) -> Failure {
    Failure {
        code: "NR-PARAMS",
        message: message.into(),
        is_params: true,
    }
}

fn domain(code: &'static str, message: impl Into<String>) -> Failure {
    Failure {
        code,
        message: message.into(),
        is_params: false,
    }
}

fn required_str(args: &Value, key: &str) -> Result<String, Failure> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| params(format!("missing or empty required string: {key}")))
}

/// The five domain areas of the commission, with the
/// estate home each one aligns and its v0 state. This
/// map is the alignment contract: Netorare orchestrates
/// across these homes; it does not silently absorb them.
pub fn fleet_map() -> Value {
    json!({
        "format": "netorare-fleet-map/1",
        "areas": [
            {
                "area": "abliteration",
                "estate_home": "Apostate (NTRanch/apostate) owns the surgery programme: direction extraction, weight surgery, preservation + two-directional refusal gates, artifact+manifest contract. Heretic is the upstream reference of record (intake only, never run). Twilight's A2 catalog is the registration point; rose serves",
                "netorare_role": "orchestration: direction by Apostate R0 (invoked, never reimplemented), surgery applied to a copy by the track worker, mandatory before/after measurement on the track probe sets, the two-directional refusal gate enforced before any registration",
                "v0_state": "track-live (checkpoint directories): ingest, Apostate direction, measured surgery, verdict, registry. GGUF bases refuse by name — Apostate R0's scope is checkpoint dirs"
            },
            {
                "area": "fine_tuning",
                "estate_home": "phlow owns the measurement half: trainlab (split/reward/receipt discipline), autoresearch (hash-chained promotion ledger), calibration (dataset export). The trainer backend is the fleet's named open follow-up; no general fine-tuning run lane exists yet",
                "netorare_role": "the trainer backend, as jobs: frozen dataset manifests, trainer adapters (ai-toolkit; torch scripts in the g-ident shape), gate hooks as first-class steps, and a provenance registry for every output artefact — consuming trainlab receipts and calibration exports where a job declares them, not rebuilding the measurement half",
                "v0_state": "track-live: finetune_run executes jobs end to end (ingest → dataset verify → device wait → adapter → gates → registry)"
            },
            {
                "area": "lora",
                "estate_home": "training proven as one-off trials (PEFT LLM pilot; kohya sd-scripts image pilot; training infra lost 2026-11-01, rebuild named). rose serves adapters (ADAPTER mechanism); boudoir enrols LoRA recipes as templates. No adapter registry exists",
                "netorare_role": "training through the fine-tune track (the ai-toolkit adapter is the LoRA shape of record) plus the registry the fleet lacked: every adapter registered with lineage (base hash, dataset manifest hash), recipe, and gate status",
                "v0_state": "track-live: lora_train executes jobs through the fine-tune track; registered adapters carry full provenance. Since 0.4.0 registration sits behind the adapter gate stack: leg-1 output artefact scan before registration (gguf-radar / estate model-gate, fail-closed), leg-3 computed eligibility (zero-gate jobs register UNGATED, never eligible), and artefact_verify re-checks the provenance chain link by link"
            },
            {
                "area": "skills",
                "estate_home": "estate custom-skills tree + boudoir skill family",
                "netorare_role": "align which skills a model-facing workflow loads, per the trigger-scoped loading doctrine",
                "v0_state": "plan-live"
            },
            {
                "area": "tool_calls",
                "estate_home": "phlow runtime + the fleet MCP servers; the L3-class tool-call battery lives in the phlow trials",
                "netorare_role": "the post-modification probe nobody owns today: re-run the tool-call battery against a model after abliteration, fine-tuning, or LoRA, and record per-surface pass/fail before serving (a modified model that cannot call the fleet's tools correctly is not aligned)",
                "v0_state": "plan-live"
            }
        ],
        "intake_law": "The GGUF intake gate binds every model artefact: gguf-radar scan before first load; the 2026-11 poisoned repos (Mir2k x2, timdedid x3 + its Ollama mirror) are hard-excluded by name.",
        "serving_law": "Rose is the estate's serving route of record; Netorare aligns models, it does not serve them.",
    })
}

/// The gated plan for one area + target. A plan executes
/// nothing; it names the steps, the gates, and the
/// provenance a run must record before it may start.
fn alignment_plan(area: &str, target: &str) -> Result<Value, Failure> {
    let steps: &[&str] = match area {
        "abliteration" => &[
            "census the target artefact (model_census) and record its sha256",
            "pass the GGUF intake gate (gguf-radar scan; hard exclusions refuse outright)",
            "record the refusal-direction method and its parameters in the run manifest",
            "run on primo only, under a named run lane with its own gate record",
            "evaluate the result against the fleet tool-call alignment probes before any serving",
            "record provenance: base artefact hash, method, parameters, output hash",
        ],
        "fine_tuning" => &[
            "census the base artefact and record its sha256",
            "pass the GGUF intake gate for the base; census the training data and record its provenance",
            "record the training configuration in the run manifest before the run starts",
            "run on primo only, under a named run lane with its own gate record",
            "evaluate against the fleet tool-call alignment probes before any serving",
            "record provenance: base hash, data provenance, configuration, output hash",
        ],
        "lora" => &[
            "census the base artefact and any existing adapters (model_census) and record hashes",
            "pass the GGUF intake gate for the base artefact",
            "record rank, target modules, and data provenance in the run manifest",
            "train on primo only, under a named run lane with its own gate record",
            "record adapter provenance: base hash, configuration, adapter hash, lineage",
        ],
        "skills" => &[
            "name the workflow and the model it runs against",
            "list the skills the workflow triggers on (trigger-scoped loading: config decides what CAN load, the skill decides what SHOULD)",
            "confirm no skill in the set authorizes a consequential tool the workflow has not been granted",
            "record the alignment: workflow, model, skill set, date",
        ],
        "tool_calls" => &[
            "name the model artefact and record its sha256",
            "run the fleet tool-call probes (the servers the model must call, at their declared surfaces)",
            "record per-server pass/fail with the probe transcripts as evidence",
            "a model failing a probe is reported as not aligned for that surface; no silent downgrade",
        ],
        _ => {
            return Err(params(format!(
                "unknown area: {area} (expected abliteration | fine_tuning | lora | skills | tool_calls)"
            )));
        }
    };
    Ok(json!({
        "format": "netorare-alignment-plan/1",
        "area": area,
        "target": target,
        "executes": false,
        "steps": steps,
        "gates": [
            "gguf-intake: scan before first load; hard-excluded publishers refuse",
            "primo-local: runs execute on primo only; no external APIs",
            "provenance: every output artefact records its full lineage before it is usable",
        ],
    }))
}

/// Load a job spec for a run tool: inline as `spec`
/// (a `netorare-job/1` object) or from `spec_path`.
/// Forces the tool's own track when the spec omits it;
/// a spec naming a different track is a params error.
fn load_spec(args: &Value, track: &str) -> Result<Value, Failure> {
    let mut spec = if let Some(spec) = args.get("spec").filter(|s| s.is_object()) {
        spec.clone()
    } else if let Some(path) = args.get("spec_path").and_then(Value::as_str) {
        crate::jobs::read_json(Path::new(path)).map_err(params)?
    } else {
        return Err(params(
            "run tools take a job spec: `spec` (object) or `spec_path`",
        ));
    };
    match spec["track"].as_str() {
        None => spec["track"] = json!(track),
        Some(found) if found == track => {}
        Some(found) => {
            return Err(params(format!(
                "spec track is {found}; this tool runs the {track} track"
            )));
        }
    }
    Ok(spec)
}

/// The Tasks surface's preflight for one run-tool call
/// (SEP-2663, see `tasks.rs`): load the spec exactly as the
/// dispatch will, then run the target engine's own
/// pre-allocation validation, so the spec refusals the
/// synchronous call produces before a job exists are
/// produced before a task is created, identically. Returns
/// the loaded spec (the task layer derives the working
/// deadline from it). One deliberate exclusion: the
/// fine-tune engine's `dataset_manifest` presence check is
/// NOT part of preflight — the engine raises it after job
/// allocation and the ingest gate, so moving it here would
/// change the synchronous surface's refusal order; in task
/// mode it lands as the task's `failed` payload instead
/// (see `tasks.rs`).
pub fn preflight_run(name: &str, args: &Value) -> Result<Value, Failure> {
    match name {
        "finetune_run" => {
            let spec = load_spec(args, "finetune")?;
            crate::jobs::validate_finetune_spec(&spec).map_err(params)?;
            Ok(spec)
        }
        "lora_train" => {
            let spec = load_spec(args, "lora")?;
            crate::jobs::validate_finetune_spec(&spec).map_err(params)?;
            Ok(spec)
        }
        "abliteration_run" => {
            let spec = load_spec(args, "abliteration")?;
            crate::abliteration::validate_abliteration_spec(&spec).map_err(params)?;
            Ok(spec)
        }
        other => Err(params(format!("unknown tool: {other}"))),
    }
}

/// Dispatch one tool call by name.
pub fn dispatch(name: &str, args: &Value) -> Result<Value, Failure> {
    match name {
        "netorare_info" => Ok(json!({
            "format": "netorare-info/1",
            "name": "netorare",
            "version": env!("CARGO_PKG_VERSION"),
            "role": "The NTRanch NSFW fleet's model-alignment MCP server: twilight's NSFW sibling.",
            "areas": ["abliteration", "fine_tuning", "lora", "skills", "tool_calls"],
            "live_tools": [
                "netorare_info", "fleet_census", "model_census", "alignment_plan",
                "dataset_manifest_create", "dataset_manifest_verify",
                "finetune_run", "lora_train", "abliteration_run",
                "job_list", "job_show", "artefact_registry", "artefact_verify"
            ],
            "gated_tools": [],
            "gated_state": "The fine-tune, LoRA, and abliteration tracks are live: runs execute as gated jobs (ingest, dataset, device, adapter, gates, registry). Unlanded capabilities elsewhere in the surface still refuse by name.",
        })),
        "fleet_census" => Ok(fleet_map()),
        "model_census" => {
            let root = required_str(args, "root")?;
            census::census_dir(Path::new(&root)).map_err(|e| domain("NR-CENSUS", e))
        }
        "alignment_plan" => {
            let area = required_str(args, "area")?;
            let target = required_str(args, "target")?;
            alignment_plan(&area, &target)
        }
        "dataset_manifest_create" => {
            let root = required_str(args, "root")?;
            let provenance = args.get("provenance").cloned().unwrap_or_else(|| json!({}));
            let manifest = crate::dataset::create_manifest(Path::new(&root), &provenance)
                .map_err(|e| domain("NR-DATASET", e))?;
            if let Some(out) = args.get("out").and_then(Value::as_str) {
                crate::jobs::write_json(Path::new(out), &manifest)
                    .map_err(|e| domain("NR-DATASET", e))?;
            }
            Ok(manifest)
        }
        "dataset_manifest_verify" => {
            let manifest = if let Some(path) = args.get("manifest_path").and_then(Value::as_str) {
                crate::jobs::read_json(Path::new(path)).map_err(params)?
            } else if let Some(manifest) = args.get("manifest").filter(|m| m.is_object()) {
                manifest.clone()
            } else {
                return Err(params(
                    "dataset_manifest_verify takes `manifest_path` or `manifest`",
                ));
            };
            crate::dataset::verify_manifest(&manifest).map_err(|e| domain("NR-DATASET", e))
        }
        "finetune_run" => {
            let spec = load_spec(args, "finetune")?;
            crate::jobs::run_finetune_job(&spec).map_err(params)
        }
        "lora_train" => {
            let spec = load_spec(args, "lora")?;
            crate::jobs::run_finetune_job(&spec).map_err(params)
        }
        "abliteration_run" => {
            let spec = load_spec(args, "abliteration")?;
            crate::abliteration::run_abliteration_job(&spec).map_err(params)
        }
        "job_list" => Ok(json!({
            "format": "netorare-job-list/1",
            "jobs_root": crate::jobs::jobs_root().display().to_string(),
            "jobs": crate::jobs::list_jobs(&crate::jobs::jobs_root()),
        })),
        "job_show" => {
            let job_id = required_str(args, "job_id")?;
            if job_id.contains('/') || job_id.contains('\\') || job_id.contains("..") {
                return Err(params("job_id must be a bare job id"));
            }
            let path = crate::jobs::jobs_root()
                .join("jobs")
                .join(&job_id)
                .join("record.json");
            crate::jobs::read_json(&path)
                .map_err(|e| domain("NR-NOT-FOUND", format!("no run record for {job_id}: {e}")))
        }
        "artefact_registry" => Ok(json!({
            "format": "netorare-artefact-registry/1",
            "jobs_root": crate::jobs::jobs_root().display().to_string(),
            "entries": crate::jobs::read_registry(&crate::jobs::jobs_root()),
        })),
        "artefact_verify" => {
            let artefact = required_str(args, "artefact")?;
            let manifest_path = args.get("manifest_path").and_then(Value::as_str);
            crate::jobs::verify_artefact(
                &crate::jobs::jobs_root(),
                &artefact,
                manifest_path.map(Path::new),
            )
            .ok_or_else(|| {
                domain(
                    "NR-NOT-FOUND",
                    format!("no registry entry names artefact: {artefact}"),
                )
            })
        }
        other => Err(params(format!("unknown tool: {other}"))),
    }
}

/// The argument a caller may pass to `model_census` to
/// census a specific file's hash for provenance records.
/// (Kept as a helper so the provenance path is one call
/// in tests and in later phases.)
pub fn artefact_sha256(path: &str) -> Result<String, Failure> {
    census::sha256_file(Path::new(path)).map_err(|e| domain("NR-CENSUS", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_tools_require_a_spec() {
        for tool in ["abliteration_run", "finetune_run", "lora_train"] {
            let failure = dispatch(tool, &json!({})).expect_err("must refuse");
            assert_eq!(failure.code, "NR-PARAMS");
            assert!(failure.is_params);
        }
    }

    #[test]
    fn run_tools_reject_a_foreign_track() {
        let failure = dispatch(
            "finetune_run",
            &json!({"spec": {"track": "abliteration", "name": "x"}}),
        )
        .expect_err("must refuse");
        assert!(failure.is_params);
    }

    #[test]
    fn plan_rejects_unknown_area_as_params() {
        let failure = dispatch("alignment_plan", &json!({"area": "nope", "target": "x"}))
            .expect_err("must refuse");
        assert!(failure.is_params);
    }

    #[test]
    fn plan_covers_every_area() {
        for area in [
            "abliteration",
            "fine_tuning",
            "lora",
            "skills",
            "tool_calls",
        ] {
            let plan = dispatch("alignment_plan", &json!({"area": area, "target": "m"}))
                .expect("plan must succeed");
            assert_eq!(plan["executes"], json!(false));
        }
    }

    #[test]
    fn info_names_the_five_areas() {
        let info = dispatch("netorare_info", &json!({})).expect("info");
        assert_eq!(info["areas"].as_array().map(Vec::len), Some(5));
    }
}
