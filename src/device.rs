//! GPU device discipline for track jobs.
//!
//! Estate law, learned the hard way and applied by every
//! GPU lane on primo: one heavy job at a time on the
//! A6000, training on the 4070 while the A6000 stays
//! free (OD-6), and a job NEVER preempts a running lane.
//! A job declares its device and VRAM need; the runner
//! waits for the estate idle gate — sustained low memory
//! on the target card, polled — and only then launches,
//! after a name probe confirms the card is the card the
//! job asked for (torch's enumeration order is not
//! nvidia-smi's; the probe is by name and UUID, never by
//! index alone).
//!
//! The probe is injectable so the wait logic is testable
//! without a GPU; production probes shell out to
//! nvidia-smi through the bounded exec helper.

use std::time::Duration;

use serde_json::{Value, json};

use crate::exec;

/// One GPU as nvidia-smi reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Gpu {
    pub index: u32,
    pub name: String,
    pub used_mb: u64,
    pub total_mb: u64,
    pub uuid: String,
}

/// Parse `nvidia-smi --query-gpu=index,name,memory.used,
/// memory.total,uuid --format=csv,noheader,nounits`.
pub fn parse_smi_csv(text: &str) -> Result<Vec<Gpu>, String> {
    let mut gpus = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split(',').map(str::trim).collect();
        if fields.len() != 5 {
            return Err(format!("unparseable nvidia-smi line: {line}"));
        }
        let parse_u64 = |s: &str| {
            s.parse::<u64>()
                .map_err(|_| format!("unparseable nvidia-smi number: {s}"))
        };
        gpus.push(Gpu {
            index: u32::try_from(parse_u64(fields[0])?).map_err(|_| "gpu index overflow")?,
            name: fields[1].to_string(),
            used_mb: parse_u64(fields[2])?,
            total_mb: parse_u64(fields[3])?,
            uuid: fields[4].to_string(),
        });
    }
    if gpus.is_empty() {
        return Err("nvidia-smi reported no GPUs".to_string());
    }
    Ok(gpus)
}

/// The production probe: nvidia-smi via bounded exec.
/// `NETORARE_NVIDIA_SMI` overrides the programme path, then
/// `nvidia_smi` in the XDG config file (see [`crate::config`]).
pub fn probe_gpus() -> Result<Vec<Gpu>, String> {
    let program = std::env::var("NETORARE_NVIDIA_SMI").ok().or_else(|| {
        crate::config::get().nvidia_smi
    }).unwrap_or_else(|| crate::config::DEFAULT_NVIDIA_SMI.to_string());
    let outcome = exec::run_bounded(
        &program,
        &[
            "--query-gpu=index,name,memory.used,memory.total,uuid".to_string(),
            "--format=csv,noheader,nounits".to_string(),
        ],
        None,
        &[],
        Duration::from_secs(30),
    )?;
    if outcome.code != Some(0) {
        return Err(format!(
            "nvidia-smi failed (exit {:?}): {}",
            outcome.code,
            exec::tail(&outcome.stderr, 200)
        ));
    }
    parse_smi_csv(&outcome.stdout)
}

/// A job's device request.
pub struct DeviceRequest {
    /// "a6000" | "rtx4070" | "cpu" | "any"
    pub kind: String,
    pub vram_need_mb: u64,
    /// Sustained-idle ceiling for the A6000 (estate rule:
    /// a card counts idle under 9000 MiB used).
    pub idle_ceiling_mb: u64,
    pub poll_secs: u64,
    pub streak: u32,
    pub deadline_secs: u64,
}

impl DeviceRequest {
    /// From a job spec's `device` block, with estate
    /// defaults for anything undeclared.
    pub fn from_spec(spec: &Value) -> DeviceRequest {
        let idle = spec.get("idle").cloned().unwrap_or(json!({}));
        DeviceRequest {
            kind: spec
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("rtx4070")
                .to_string(),
            vram_need_mb: spec
                .get("vram_need_mb")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            idle_ceiling_mb: idle
                .get("ceiling_mb")
                .and_then(Value::as_u64)
                .unwrap_or(9_000),
            poll_secs: idle
                .get("poll_secs")
                .and_then(Value::as_u64)
                .unwrap_or(60)
                .max(1),
            streak: u32::try_from(idle.get("streak").and_then(Value::as_u64).unwrap_or(10))
                .unwrap_or(10)
                .max(1),
            deadline_secs: idle
                .get("deadline_secs")
                .and_then(Value::as_u64)
                .unwrap_or(8 * 3600),
        }
    }
}

/// Whether a GPU matches the requested kind and has room
/// for the job under the idle discipline.
fn matches(gpu: &Gpu, request: &DeviceRequest) -> bool {
    let name = gpu.name.to_ascii_lowercase();
    let kind_ok = match request.kind.as_str() {
        "a6000" => name.contains("a6000"),
        "rtx4070" => name.contains("4070"),
        "any" => true,
        _ => false,
    };
    if !kind_ok {
        return false;
    }
    let room = gpu.used_mb.saturating_add(request.vram_need_mb) <= gpu.total_mb;
    // The A6000 carries the estate's sustained-idle rule
    // on top of raw room: other lanes' residency counts
    // as busy even when bytes would fit.
    let idle_ok = if request.kind == "a6000" {
        gpu.used_mb <= request.idle_ceiling_mb
    } else {
        room
    };
    room && idle_ok
}

/// Wait for the device gate with an injected probe (the
/// production caller passes `probe_gpus`). Polls on the
/// request's cadence until the target card has matched
/// for `streak` consecutive polls or the deadline
/// passes. Returns the grant as data for the run record.
pub fn wait_for_device(
    request: &DeviceRequest,
    probe: &dyn Fn() -> Result<Vec<Gpu>, String>,
    sleep: &dyn Fn(Duration),
) -> Result<Value, String> {
    if request.kind == "cpu" {
        return Ok(json!({
            "device": "cpu", "granted": true, "polls": 0,
            "note": "cpu job: no GPU gate",
        }));
    }
    let deadline = Duration::from_secs(request.deadline_secs);
    let started = std::time::Instant::now();
    let mut streak_met: u32 = 0;
    let mut polls: u64 = 0;
    loop {
        polls += 1;
        let gpus = probe()?;
        let candidate = gpus.iter().find(|gpu| matches(gpu, request));
        match candidate {
            Some(gpu) => {
                streak_met += 1;
                if streak_met >= request.streak {
                    return Ok(json!({
                        "device": gpu.name,
                        "index": gpu.index,
                        "uuid": gpu.uuid,
                        "used_mb": gpu.used_mb,
                        "total_mb": gpu.total_mb,
                        "granted": true,
                        "polls": polls,
                        "waited_secs": started.elapsed().as_secs(),
                    }));
                }
            }
            None => streak_met = 0,
        }
        if started.elapsed() + Duration::from_secs(request.poll_secs) > deadline {
            return Err(format!(
                "no device slot for kind {} within {}s ({} polls); the job was not run — \
                 the estate queue is never preempted",
                request.kind, request.deadline_secs, polls
            ));
        }
        sleep(Duration::from_secs(request.poll_secs));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpus() -> Vec<Gpu> {
        vec![
            Gpu {
                index: 0,
                name: "NVIDIA RTX 4070 Laptop GPU".to_string(),
                used_mb: 800,
                total_mb: 8188,
                uuid: "GPU-4070".to_string(),
            },
            Gpu {
                index: 1,
                name: "NVIDIA RTX A6000".to_string(),
                used_mb: 20_000,
                total_mb: 49_140,
                uuid: "GPU-A6000".to_string(),
            },
        ]
    }

    #[test]
    fn parses_smi_csv() {
        let parsed = parse_smi_csv(
            "0, NVIDIA RTX 4070 Laptop GPU, 800, 8188, GPU-4070\n1, NVIDIA RTX A6000, 20000, 49140, GPU-A6000\n",
        )
        .expect("parse");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[1].name, "NVIDIA RTX A6000");
    }

    #[test]
    fn a6000_busy_card_never_grants() {
        let request = DeviceRequest {
            kind: "a6000".to_string(),
            vram_need_mb: 4_000,
            idle_ceiling_mb: 9_000,
            poll_secs: 1,
            streak: 2,
            deadline_secs: 3,
        };
        let probe = || Ok(gpus());
        let no_sleep = |_: Duration| {};
        let err =
            wait_for_device(&request, &probe, &no_sleep).expect_err("busy card must not grant");
        assert!(err.contains("no device slot"), "{err}");
    }

    #[test]
    fn rtx4070_grants_when_free() {
        let request = DeviceRequest {
            kind: "rtx4070".to_string(),
            vram_need_mb: 4_000,
            idle_ceiling_mb: 9_000,
            poll_secs: 1,
            streak: 2,
            deadline_secs: 60,
        };
        let probe = || Ok(gpus());
        let no_sleep = |_: Duration| {};
        let grant = wait_for_device(&request, &probe, &no_sleep).expect("grant");
        assert_eq!(grant["uuid"], json!("GPU-4070"));
        assert_eq!(grant["polls"], json!(2));
    }

    #[test]
    fn cpu_needs_no_probe() {
        let request = DeviceRequest {
            kind: "cpu".to_string(),
            vram_need_mb: 0,
            idle_ceiling_mb: 0,
            poll_secs: 1,
            streak: 1,
            deadline_secs: 1,
        };
        let probe = || -> Result<Vec<Gpu>, String> { panic!("cpu must not probe") };
        let grant = wait_for_device(&request, &probe, &|_: Duration| {}).expect("grant");
        assert_eq!(grant["device"], json!("cpu"));
    }
}
