<p align="center">
  <img src="docs/hero-netorare-cordelia.png" alt="Netorare — Cordelia, netorare's guide" width="100%">
</p>

# netorare

<a href="./LICENSE"><img src="https://img.shields.io/badge/License-Apache%202.0-blue.svg" alt="License: Apache 2.0"></a>

**Netorare — the NTRanch NSFW fleet's model-alignment MCP server:
your models, your gates, your fleet.** Twilight's NSFW sibling: where
twilight is the SFW side's local-engines front desk, netorare is the
front desk for *modifying* the NSFW fleet's local models — aligning
abliteration, fine-tuning, LoRA training and management, skills, and
tool-call behaviour so one server can work on any and every aspect of
the fleet (torogao, ardor, ache, neemu, boudoir, mesmer, torori, and
the models they run on).

A Rust MCP server on the fleet's standardized pattern: rmcp, the
modern protocol era only (2026-07-28), sessions opening with
`server/discover`. Legacy contact is refused at the stdio front door
with a typed error naming the one supported version.

<div align="center">

<details>
<summary><strong>The v0 surface — honest about its state</strong></summary>

Live (read-only / plan class):

- `netorare_info` — identity, version, the five areas, live/gated state.
- `fleet_census` — the alignment map of record: the five domain areas,
  each area's estate home, netorare's role, and the intake/serving laws.
- `model_census` — a read-only census of model artefacts on disk:
  path, kind, size, and GGUF intake state. Presence is never
  clearance; the census loads nothing.
- `alignment_plan` — the gated plan for one operation in one area:
  steps, gates, and the provenance a run must record. Executes nothing.
- `dataset_manifest_create` / `dataset_manifest_verify` — frozen
  dataset manifests (`netorare-dataset-manifest/1`): every file
  hashed, provenance carried, drift named exactly.
- `job_list` / `job_show` / `artefact_registry` — the run records
  and the provenance registry, read back.

Live (the tracks — jobs, gates, provenance):

- `finetune_run` / `lora_train` — a `netorare-job/1` spec runs the
  estate sequence: ingest gate, dataset-manifest verification, GPU
  device wait (never preempts), trainer adapter (`ai_toolkit`, the
  Prima Wan LoRA shape; `torch_script`, the g-ident training shape),
  declared gates (identity via the g-ident stage, the estate
  media-QA gate, or any gate command), and registration of every
  output with its provenance chain.
- `abliteration_run` — direction by Apostate R0, surgery on a copy
  (the original re-hashed to prove it untouched), mandatory
  before/after measurement on the track probe sets, and the
  two-directional verdict: safety retention is a hard gate, and a
  capability cost above the refusal gain is reported, never shipped
  silently. The same job runs by hand: `netorare --run-job spec.json`.

</details>

<details>
<summary><strong>The laws it runs under</strong></summary>

- **GGUF intake gate.** Every model artefact is scanned with
  gguf-radar before first load. The five poisoned repos of 2026-11
  (Mir2k ×2, timdedid ×3, plus its Ollama mirror) are hard-excluded
  by name, regardless of scan result.
- **Primo-local runs.** Abliteration, fine-tuning, and training runs
  execute on the estate workstation only. No external APIs.
- **Provenance.** Every output artefact records its full lineage —
  base hash, method, parameters, output hash — before it is usable.
- **Rose serves; netorare aligns.** Serving stays with the estate's
  serving route of record. A modified model that cannot call the
  fleet's tools correctly is not aligned, and netorare says so.
- **NSFW-side only.** Netorare is an NTRanch server. Nothing here
  crosses to the SFW side.

</details>

<details>
<summary><strong>Status</strong></summary>

Development register **0.3.0** — the front desk
(census + plans) plus the tracks: fine-tune, LoRA, and abliteration
runs live as gated jobs with a provenance registry, the TUI
(`netorare --tui`, now with a jobs page), and the Linux + Android
(arm64-v8a) native builds, all gated on primo under the commission
records (`~/workspace/netorare-20261202/RECORD.md` and
`TRACKS-RECORD.md` on the estate workstation). Version home:
`CITATION.cff`.

</details>

<details>
<summary><strong>License</strong></summary>

Apache-2.0 — see [LICENSE](LICENSE).

</details>

</div>
