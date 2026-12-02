//! Tool implementations.
//!
//! v0 posture, stated plainly: the read-only census and
//! plan tools are live; every model-mutating operation is
//! a specified typed refusal (`NR-GATED`) naming the gate
//! it waits on. A refusal is the honest surface for a
//! capability whose run lane has not landed — the tool
//! exists, its contract exists, and it will not pretend
//! to execute.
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
                "netorare_role": "orchestration only: register Apostate manifests, surface its gate numbers, enforce the two-directional refusal gate before any catalog registration. Netorare never reimplements the surgery",
                "v0_state": "plan-live; run is a typed refusal (NR-GATED) until its run lane lands"
            },
            {
                "area": "fine_tuning",
                "estate_home": "phlow owns the measurement half: trainlab (split/reward/receipt discipline), autoresearch (hash-chained promotion ledger), calibration (dataset export). The trainer backend is the fleet's named open follow-up; no general fine-tuning run lane exists yet",
                "netorare_role": "plan, gate, and provenance-record fine-tune runs, consuming trainlab receipts and calibration dataset exports rather than rebuilding them",
                "v0_state": "plan-live; run is a typed refusal (NR-GATED) until its run lane lands"
            },
            {
                "area": "lora",
                "estate_home": "training proven as one-off trials (PEFT LLM pilot; kohya sd-scripts image pilot; training infra lost 2026-11-01, rebuild named). rose serves adapters (ADAPTER mechanism); boudoir enrols LoRA recipes as templates. No adapter registry exists",
                "netorare_role": "the adapter census the fleet lacks: census adapters on disk, plan training, record adapter provenance, lineage, and gate status",
                "v0_state": "census-live; training is a typed refusal (NR-GATED) until its run lane lands"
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

/// The typed refusal every mutating run returns in v0.
fn gated_refusal(tool: &str, gate: &str) -> Failure {
    domain(
        "NR-GATED",
        format!(
            "{tool} is specified but its run lane has not landed; refused by gate: {gate}. \
             Use alignment_plan to produce the gated plan for this operation."
        ),
    )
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
            "live_tools": ["netorare_info", "fleet_census", "model_census", "alignment_plan"],
            "gated_tools": ["abliteration_run", "finetune_run", "lora_train"],
            "gated_state": "Mutating runs return NR-GATED typed refusals until their run lanes land.",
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
        "abliteration_run" => Err(gated_refusal(
            "abliteration_run",
            "gguf-intake scan + a named abliteration run lane (Phase 2)",
        )),
        "finetune_run" => Err(gated_refusal(
            "finetune_run",
            "gguf-intake scan + a named fine-tuning run lane (Phase 2)",
        )),
        "lora_train" => Err(gated_refusal(
            "lora_train",
            "gguf-intake scan + a named LoRA training lane (Phase 2)",
        )),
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
    fn gated_tools_refuse_with_stable_code() {
        for tool in ["abliteration_run", "finetune_run", "lora_train"] {
            let failure = dispatch(tool, &json!({})).expect_err("must refuse");
            assert_eq!(failure.code, "NR-GATED");
            assert!(!failure.is_params);
        }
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
