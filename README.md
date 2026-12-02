<p align="center">
  <img src="docs/hero-netorare-cordelia.png" alt="Netorare — Cordelia, netorare's guide" width="100%">
</p>

# netorare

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

Specified, gated (typed refusals until their run lanes land):

- `abliteration_run`, `finetune_run`, `lora_train` — each returns
  `NR-GATED`, naming the gates it waits on. A refusal is the honest
  surface for a capability whose lane has not landed; the contract
  exists today, the execution lands under its own gate record.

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

Development register **0.1.0** — the first release: the front desk
(census + plans + gated run contracts), the TUI (`netorare --tui`,
headless-verified), and the Linux + Android (arm64-v8a) native builds,
all gated on primo under the commission record
(`~/workspace/netorare-20261202/RECORD.md` on the estate workstation).
The Phase 2 run lanes land as named follow-on tranches. Version home:
`CITATION.cff`.

</details>

<details>
<summary><strong>License</strong></summary>

Apache-2.0 — see [LICENSE](LICENSE).

</details>

</div>
