# Capability doc — netorare

- **Server:** netorare 0.7.0 (`io.github.NTRanch/netorare`)
- **Implementation:** rmcp
- **Protocol era:** 2026-07-28
- **Transport:** stdio
- **Surface of record:**
  - The installed server at `/opt/netorare/bin/netorare` (bespoke specs generated from source commit `8bd0e3c`)
  - This repo's source at `main` tip `8bd0e3c`
- **Evidence rule:** every claim below traces to a live probe of the installed server (2026-12-11) or to source in this tree — file and line named where it matters.
- **Scope:** this doc is descriptive and prescriptive only; it changes no code.
- **Tree note:** netorare is the NTRanch NSFW fleet's server and a separate tree from its SFW sibling; nothing in this doc is imported from any SFW-side tree.

---

## Format spec — the fixed section set for every fleet capability doc

- Every fleet MCP server carries one capability doc in its repo's docs, following this exact section set, in this order:
  - **0. Header**
    - Server name, version, registry name, implementation, protocol era, transport
    - The surface of record (installed binary / card / specs) and the date of the probe the doc rests on
    - Example:
    ```markdown
    # Capability doc — netorare

    - **Server:** netorare 0.7.0 (`io.github.NTRanch/netorare`)
    - **Implementation:** rmcp
    - **Protocol era:** 2026-07-28
    - **Transport:** stdio
    - **Surface of record:** the installed server at `/opt/netorare/bin/netorare` (probe date 2026-12-11)
    ```
  - **1. Instructions**
    - The server's `instructions` string, drafted to the surveyed pattern (see the fleet instructions survey)
    - First line ≤ 250 chars carrying the key rule (some clients show only the first 250 chars of a deferred server's first line)
    - Call rules paired with skip rules
    - Failure behaviour stated
    - Total ≤ 2,048 chars (the known client truncation ceiling)
    - The doc prints the string verbatim and its two counts
    - Example (excerpt — the string as entered, first and last lines shown):
    ```json
    "instructions": "Align NSFW-fleet models only through netorare's gated tracks: census and plan first (model_census, alignment_plan), and never load, serve, or hand-modify a model artefact outside a gated run.\n…\nRead every refusal by its code and stop: a gate FAIL or SUSPICIOUS blocks registration, an unregistered artefact is NR-NOT-FOUND, and a GGUF base refuses abliteration by name — a refusal is the gate working, not an error to route around."
    ```
  - **2. Capability declarations**
    - Field by field, alphabetical (completions, experimental, extensions, logging, prompts, resources, tools)
    - Current declaration (from a live discover/probe or the code)
    - Recommended declaration
    - The behaviour that backs it — or why it stays undeclared
    - No recommended declaration without the behaviour that backs it
    - Example (one field, entered as netorare enters it):
    ```json
    "resources": {}
    ```
    - Example (the field's doc entry):
    ```markdown
    - **Current:** declared `{}`
    - **Recommended:** keep `{}`
    - **Why:** `list_resources` returns exactly one resource and `read_resource` renders it from live state; no `subscribe` (no update notifications exist) and no `listChanged` (the list is static per build).
    ```
  - **3. Per-tool annotations**
    - A table over *every* tool from a live `tools/list`
    - The four hints (readOnly, destructive, idempotent, openWorld)
    - Current value (or "unset → spec default") and recommended value
    - Each justified by what the tool does in code
    - The meaning of each hint, with its spec citation
    - Example (one tool's row, and the profile it should carry):
    ```markdown
    | model_census | unset → F | unset → T | unset → F | unset → T | T | F | T | F | Read-only census of artefacts under `root`; loads nothing. |
    ```
    ```json
    "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
    ```
  - **4. Completions candidates**
    - Which prompt arguments / resource-template variables should complete, and from which server-held set
    - If no surface exists where completions apply, the doc says so plainly, with the evidence
    - Example (the exchange a candidate would serve):
    ```json
    → { "method": "completion/complete",
        "params": {
          "ref": { "type": "ref/prompt", "name": "plan" },
          "argument": { "name": "area", "value": "lo" } } }

    ← { "result": { "completion": {
          "values": ["lora"],
          "total": 1, "hasMore": false } } }
    ```
    - Example (the no-surface verdict, as netorare's doc states it):
    ```markdown
    - **Verdict: none.** Live probes return `-32601` (method not found) for both `prompts/list` and `resources/templates/list`, and the single resource is a fixed URI with no template variables — there is no argument surface a `completion/complete` handler could serve.
    ```
  - **5. Structured-output candidates**
    - Which tools should declare `outputSchema` and return `structuredContent` (schema shape sketched for the top candidates)
    - Which stay text, and why
    - Example (one candidate's declaration):
    ```json
    "outputSchema": { "type": "object", "properties": { "job_id": { "type": "string" }, "track": { "type": "string" }, "status": { "type": "string" } }, "required": ["job_id", "track", "status"] }
    ```
  - **6. Gaps summary**
    - The delta between current and recommended, ordered by value
    - The implementation backlog this doc creates
    - Example (one gap entry):
    ```markdown
    - **1. No annotations on any tool.**
      - Spec defaults present every pure read as a destructive open-world write.
      - Fix: set the §3 profiles in `tool_definitions`. Declaration only, no behaviour change.
    ```

---

## 1. Instructions

- **Current state: LANDED on branch `pax/netorare-mcp-features-20261211` (2026-12-11 feature wave).** The §1 draft below is now the live `INSTRUCTIONS` string in `get_info`; the prior single-line string is history.
  - A live `server/discover` against the installed server returns an `instructions` string of **2,017 chars on a single line** — under the 2,048 total ceiling, but the first line *is* the whole string (2,017 chars), so a client showing only the first 250 chars of a deferred server's first line truncates it mid-description ("…models. Census and —") and never reaches the gate rules, the Tasks/Events guidance, or the refusal semantics the string carries later.
  - In source, the string is the `INSTRUCTIONS` const (`src/server.rs:76`), set in `get_info` (`src/server.rs`, `info.instructions = Some(INSTRUCTIONS.to_string())`).
  - The content itself is accurate against the live surface — gated tracks, adapter gate stack, Tasks and Events extensions, GGUF intake law, primo-local, NSFW-side only — so the fix is re-formatting and tightening, not re-writing: the draft below carries the same rules with the key rule on a ≤250-char first line.
- **Counts (draft below):** 1,823 chars total; first line 191 chars.
- **Cite:** [MCP schema — `instructions` on the discover/initialize result](https://modelcontextprotocol.io/specification/2026-07-28/schema)
- **What you enter (LANDED on the feature branch — the string below is verbatim in source):**

```json
"instructions": "Align NSFW-fleet models only through netorare's gated tracks: census and plan first (model_census, alignment_plan), and never load, serve, or hand-modify a model artefact outside a gated run.\nNetorare is the NTRanch NSFW fleet's model-alignment server: abliteration, fine-tuning, LoRA training, skills, and tool-call alignment over the fleet's local models, primo-local only. Rose serves models; netorare aligns them. NSFW-side only: nothing here crosses to the SFW side.\nRead before you run: netorare_info for the live surface, fleet_census for the alignment map and its intake and serving laws, job_list / job_show for run records, artefact_registry / artefact_verify for provenance chains.\nA fine-tune or LoRA run needs a dataset manifest that verifies: dataset_manifest_create to freeze one, dataset_manifest_verify before submitting. Runs take a netorare-job/1 spec, inline as spec or by spec_path (finetune_run, lora_train, abliteration_run).\nEvery run passes the estate sequence: ingest gate, dataset-manifest verification, GPU device wait that never preempts, trainer adapter, declared gates, then registration — every output artefact-scanned before registration (gguf-radar / model-gate, fail-closed). A job declaring no gates registers its outputs UNGATED, never serving-eligible.\nThe GGUF intake gate binds every artefact: gguf-radar scan before first load; the 2026-11 poisoned repos are hard-excluded by name. Presence in a census is never clearance.\nIf the task is serving a model, SFW-side work, or anything outside the five alignment areas, do not call netorare at all.\nRead every refusal by its code and stop: a gate FAIL or SUSPICIOUS blocks registration, an unregistered artefact is NR-NOT-FOUND, and a GGUF base refuses abliteration by name — a refusal is the gate working, not an error to route around."
```

- **Drafting notes:**
  - The draft drops the prior string's Tasks/Events mechanics (task handles, `events/list` / `events/poll` event names) to fit the ceilings; those mechanics are extension-negotiation detail a client discovers from the declared capabilities (§2), and the run tools behave identically without them. If the Owner prefers them kept, the read-before-you-run line is the cut candidate.
  - Everything else in the live string is preserved in substance: the five areas, the estate sequence, the UNGATED rule, the GGUF intake law, primo-local, and the NSFW-side boundary.

## 2. Capability declarations

- **Source:** the live `server/discover` result (installed server, 2026-12-11).
- **Current declarations, as returned:**

```json
"capabilities": {
  "extensions": {
    "io.modelcontextprotocol/events": { "delivery": ["poll"] },
    "io.modelcontextprotocol/tasks": {},
    "io.modelcontextprotocol/ui": { "mimeTypes": ["text/html;profile=mcp-app"] }
  },
  "resources": {},
  "tools": {}
}
```

- **Net:**
  - The declared set is honest and fully backed in code (see extensions below).
  - The capability-class gaps are elsewhere: the single-line `instructions` (§1) and the missing tool annotations (§3).

### completions

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - No surface exists for completions to attach to: live `prompts/list` and `resources/templates/list` both return `-32601` (method not found), and the single resource is a fixed URI (see §4).
  - Declaring it would promise a handler with nothing to complete.
- **Cite:** [MCP — Completion](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/completion)
- **What you enter** (only if a surface existed — netorare enters nothing):

```json
"completions": {}
```

### experimental

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - The server offers no experimental, non-standard capability.
  - Everything it does is in the era's core surface or the three declared extensions.
- **Cite:** [MCP schema — `experimental` capability map](https://modelcontextprotocol.io/specification/2026-07-28/schema)
- **What you enter** (netorare enters nothing):

```json
"experimental": {}
```

### extensions

- **Current:** `io.modelcontextprotocol/events` with `delivery: ["poll"]`; `io.modelcontextprotocol/tasks` `{}`; `io.modelcontextprotocol/ui` with `mimeTypes: ["text/html;profile=mcp-app"]`
- **Recommended:** keep, unchanged
- **Why:**
  - Tasks is backed in code: `get_info` builds capabilities with `enable_tasks()` (`src/server.rs`), and `call_tool` routes the three run tools to the task path when the client negotiated the extension (`src/tasks.rs`); `tasks/get` / `tasks/cancel` are served from the task store.
  - Events is backed: `get_info` inserts the Events key with `delivery: ["poll"]`, and `on_custom_request` serves `events/list` / `events/poll` over the durable log (`src/events.rs`), serving any client (a client's declaration of the extension is optional under SEP-3415 — the 2026-12-16 cure removed the declaration gate that answered undeclared clients `-32601` despite the advertisement) and refusing push modes as method-not-found.
  - UI is backed: `src/app.rs` serves the census + job board as the `ui://netorare/model-census-board` resource, and `model_census`'s tool definition carries the `_meta.ui.resourceUri` link — both verified live.
- **Cite:** [MCP — Extensions overview](https://modelcontextprotocol.io/extensions/overview)
- **What you enter:**

```json
"extensions": { "io.modelcontextprotocol/events": { "delivery": ["poll"] }, "io.modelcontextprotocol/tasks": {}, "io.modelcontextprotocol/ui": { "mimeTypes": ["text/html;profile=mcp-app"] } }
```

### logging

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - The server emits no `notifications/message` on the core surface; its lifecycle reporting rides the declared Events extension instead.
  - Logging is also deprecated in the 2026-07-28 era.
  - Nothing to declare.
- **Cite:** [MCP — Logging](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/logging)
- **What you enter** (netorare enters nothing):

```json
"logging": {}
```

### prompts

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - The server defines no prompts; since the 2026-12-11 feature wave, `prompts/list` and `resources/templates/list` answer empty lists (the guard forwards both to the handler, which returns the SDK's empty defaults) instead of `-32601`.
  - Its guidance to callers belongs in `instructions` (§1), not in prompt templates it does not have.
  - The former `-32601` answer was §6 gap 4 — closed by the feature wave.
- **Cite:** [MCP — Prompts](https://modelcontextprotocol.io/specification/2026-07-28/server/prompts)
- **What you enter** (netorare enters nothing):

```json
"prompts": { "listChanged": false }
```

### resources

- **Current:** declared `{}`
- **Recommended:** keep `{}`
- **Why:**
  - Backed: `list_resources` returns exactly one resource (the Apps board, `ui://netorare/model-census-board`) and `read_resource` renders it from live state; any other URI is a typed refusal (`src/server.rs`).
  - No `subscribe` — no resource-update notifications exist.
  - No `listChanged` — the list is one static entry per build; both flags correctly absent.
- **Cite:** [MCP — Resources](https://modelcontextprotocol.io/specification/2026-07-28/server/resources)
- **What you enter:**

```json
"resources": {}
```

### tools

- **Current:** declared `{}`
- **Recommended:** keep `{}`
- **Why:**
  - Backed: 13 tools served from compiled-in definitions (`tool_definitions()`, `src/server.rs`).
  - No `listChanged` — the tool list cannot change within a build, so the flag's absence is accurate.
- **Cite:** [MCP — Tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
- **What you enter:**

```json
"tools": {}
```

## 3. Per-tool annotations

- **Source:** live `tools/list` — **13 tools**. As probed 2026-12-11 before the feature wave, none carried an `annotations` object; **as landed on `pax/netorare-mcp-features-20261211`, all 13 carry the recommended profiles below** (verified by live probe of the branch build: annotations 13/13).
- **In source:** `tool_definitions()` (`src/server.rs`) builds each `Tool` from name, description, and input schema only; no annotation profile exists anywhere in the tree (`rg annotations src/` → no hits).
- **Defaults:** because everything is unset, the spec defaults apply to all 13 tools: readOnly **F**, destructive **T**, idempotent **F**, openWorld **T** — the exact inverse of reality for the nine pure reads, and no distinction at all between `job_list` and `finetune_run`.
- **Cite:** [MCP — Tools (annotations)](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
- **What you enter — the read profile** (nine tools):

```json
"annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
```

- **What you enter — the run/write profile** (four tools):

```json
"annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false }
```

- **What you enter — the manifest-create profile** (one tool; deterministic write):

```json
"annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
```

- **What each hint means** (spec wording, [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)):
  - **`readOnlyHint`** — if true, the tool does not modify its environment.
    - Default when omitted: **false**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **`destructiveHint`** — if true, the tool may perform destructive updates to its environment; if false, the tool performs only additive updates.
    - Meaningful only when `readOnlyHint` is false.
    - Default when omitted: **true**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **`idempotentHint`** — if true, calling the tool repeatedly with the same arguments will have no additional effect on its environment.
    - Meaningful only when `readOnlyHint` is false.
    - Default when omitted: **false**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **`openWorldHint`** — if true, the tool may interact with an "open world" of external entities; if false, the tool's domain of interaction is closed.
    - The schema's own example: the world of a web search tool is open, whereas that of a memory tool is not.
    - Default when omitted: **true**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **Standing caveat (the schema's own note):** all annotation properties are *hints* — they are not guaranteed to faithfully describe tool behaviour, and clients should never make tool-use decisions based on annotations received from untrusted servers.
    - Cite: [MCP — Tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)

### Reads — recommended T / F / T / F for all nine

- **Verdict:** every one is a pure read over server-held or filesystem state with no side effects; the current spec-default profile (F / T / F / T) inverts each of them.
- **Why:** census, plan, verify, and record reads change nothing — `model_census` "loads nothing" by its own definition, `alignment_plan` "executes nothing", and the verify tools re-check hashes against the live tree without writing.

| Tool | readOnly cur → rec | destructive cur → rec | idempotent cur → rec | openWorld cur → rec | Justification (from the tool definitions) |
|---|---|---|---|---|---|
| netorare_info | unset → F → **T** | unset → T → **F** | unset → F → **T** | unset → T → **F** | Server identity and live/gated state; constant per build. |
| fleet_census | unset → F → **T** | unset → T → **F** | unset → F → **T** | unset → T → **F** | The alignment map of record; a compiled-in read. |
| model_census | unset → F → **T** | unset → T → **F** | unset → F → **T** | unset → T → **F** | Census of artefacts under `root`; presence is never clearance and the census loads nothing. Also carries the `_meta.ui` board link (not an annotation concern). |
| alignment_plan | unset → F → **T** | unset → T → **F** | unset → F → **T** | unset → T → **F** | Names the steps, gates, and provenance for one operation; executes nothing. |
| dataset_manifest_verify | unset → F → **T** | unset → T → **F** | unset → F → **T** | unset → T → **F** | Re-hashes the live tree against a manifest and names drift; writes nothing. |
| job_list | unset → F → **T** | unset → T → **F** | unset → F → **T** | unset → T → **F** | Lists run records under the jobs root, newest first. |
| job_show | unset → F → **T** | unset → T → **F** | unset → F → **T** | unset → T → **F** | Reads one job's full run record by `job_id`. |
| artefact_registry | unset → F → **T** | unset → T → **F** | unset → F → **T** | unset → T → **F** | Reads every registered output with its provenance chain and serving eligibility. |
| artefact_verify | unset → F → **T** | unset → T → **F** | unset → F → **T** | unset → T → **F** | Re-verifies a provenance chain link by link (hashes, base pin, manifest freeze); a check, not a change. |

### Writes and runs — recommended F / F / F / F (F / F / T / F for manifest create)

- **Verdict:** the three run tools and the manifest writer are additive — they create new jobs, new manifests, and new registered artefacts; none deletes or overwrites an existing artefact (abliteration operates on a copy and re-hashes the original to prove it untouched).
- **The load-bearing distinction the defaults erase:** today a client cannot tell `finetune_run` — a real GPU job behind gates — apart from `job_list` by annotations; both read as destructive open-world writes.

| Tool | readOnly cur → rec | destructive cur → rec | idempotent cur → rec | openWorld cur → rec | Justification |
|---|---|---|---|---|---|
| dataset_manifest_create | unset → F → **F** | unset → T → **F** | unset → F → **T** | unset → T → **F** | Hashes a dataset tree into a manifest; writes a file only when `out` is given. Idempotent T: the manifest is a deterministic hash over the file list, so re-creating with the same inputs converges to the identical manifest. |
| abliteration_run | unset → F → **F** | unset → T → **F** | unset → F → **F** | unset → T → **F** | Executes a real job: surgery on a copy, before/after measurement, registration of a new artefact. Not idempotent — each call is a new job with a new run record. |
| finetune_run | unset → F → **F** | unset → T → **F** | unset → F → **F** | unset → T → **F** | Executes a real gated job (ingest, manifest verify, device wait, trainer adapter, gates, registration). A retry is a second job, never the same call. |
| lora_train | unset → F → **F** | unset → T → **F** | unset → F → **F** | unset → T → **F** | The LoRA shape of the fine-tune track; same gates and registration, same reasoning. |

- **openWorld F is correct for all 13:** netorare interacts only with primo-local models, datasets, job records, and its own registry — a closed estate domain, never an open set of external entities. The trainer adapters and gate commands it runs are estate-configured, not caller-supplied open-world targets.

## 4. Completions candidates

- **Verdict: none — plainly, with the evidence.**
- **Why:**
  - Completions attach to prompt arguments and resource-template variables.
  - Live probes of the installed server return `-32601` (method not found) for both `prompts/list` and `resources/templates/list`.
  - The single resource is a fixed URI (`ui://netorare/model-census-board`) with no template variables.
  - There is no argument surface a `completion/complete` handler could serve, so the `completions` capability stays undeclared (§2).
- **The near-misses worth recording:**
  - `job_show`'s `job_id` is chosen from a server-held set (the ids `job_list` returns), and `artefact_verify`'s `artefact` from the registry `artefact_registry` returns — both *look* like completions candidates.
  - But completions do not apply to tool arguments — only to prompt arguments and resource-template variables.
  - If netorare ever grows prompts (e.g. a "plan" prompt taking an `area` argument), that argument becomes the first real candidate, completing from the five fixed areas (abliteration, fine_tuning, lora, skills, tool_calls).
  - Until then: nothing to build.
- **Cite:** [MCP — Completion](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/completion)
- **What you enter** (the exchange shape, for when a surface exists — netorare serves none today):

```json
→ { "method": "completion/complete",
    "params": {
      "ref": { "type": "ref/prompt", "name": "plan" },
      "argument": { "name": "area", "value": "lo" } } }

← { "result": { "completion": {
      "values": ["lora"],
      "total": 1, "hasMore": false } } }
```

## 5. Structured-output candidates

- **The state today:**
  - Before the feature wave, no tool declared an `outputSchema` and none returned `structuredContent`. **As landed on the feature branch, all 13 declare `outputSchema` and every success result returns `structuredContent` alongside the pretty text** (verified live: `netorare_info` and `model_census` carry `structuredContent`; error results stay text by design).
  - Verified live: a `netorare_info` call returns `content` (pretty-printed JSON text) and `isError` only — no `structuredContent` key.
  - In source: the `call_tool` wrapper (`src/server.rs`) serializes the handler's payload `Value` as pretty JSON text via `success_result`; the structured value exists in hand and is flattened to text at the last step.
  - Failures return `isError` results carrying compact JSON `{"error": {"code", "message"}}` — already machine-shaped, by design.
- **Recommendation (LANDED):** return `structuredContent` alongside the text and declare `outputSchema` — the payload was already a structured `Value` at the wrapper; this was emission-plus-declaration work, not new payload design. Schemas are pinned from the handlers' actual returns, with `additionalProperties: true` because run records and registry entries grow fields with the engine.
- **Cite:** [MCP — Tools (`outputSchema` / `structuredContent`)](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)

- **Candidate 1 — model_census** (the census every caller runs before a run; field set per the tool definition, to be pinned from the handler's return value at implementation time)
  - **What you enter:**

```json
"outputSchema": { "type": "object", "properties": { "artefacts": { "type": "array", "items": { "type": "object", "properties": { "path": { "type": "string" }, "kind": { "type": "string" }, "size": { "type": "integer" }, "intake_state": { "enum": ["unscanned", "hard-excluded", "not-a-gguf"] } } } } } }
```

- **Candidate 2 — job_show / job_list** (the run record is the receipt every gate verdict travels in)
  - **What you enter:**

```json
"outputSchema": { "type": "object", "properties": { "job_id": { "type": "string" }, "track": { "type": "string" }, "status": { "type": "string" }, "gate_verdicts": { "type": "array", "items": { "type": "object" } } }, "required": ["job_id", "track", "status"] }
```

- **Candidate 3 — artefact_registry / artefact_verify** (provenance chains are consumed by other gates, not read by eye)
  - **What you enter:**

```json
"outputSchema": { "type": "object", "properties": { "artefact": { "type": "string" }, "base_sha256": { "type": "string" }, "dataset_manifest_hash": { "type": "string" }, "gate_verdicts": { "type": "array", "items": { "type": "object" } }, "serving_eligible": { "type": "boolean" }, "ok": { "type": "boolean" } } }
```

- **Candidate 4 — netorare_info / fleet_census** (the identity and map payloads; the `netorare-info/1` envelope is already named in the live output)
  - **What you enter:**

```json
"outputSchema": { "type": "object", "properties": { "format": { "type": "string" }, "name": { "type": "string" }, "version": { "type": "string" }, "live_tools": { "type": "array", "items": { "type": "string" } }, "gated_tools": { "type": "array", "items": { "type": "string" } } }, "required": ["format", "name", "version"] }
```

- **The remaining tools** (alignment_plan, dataset_manifest_create / _verify, and the three run tools' run records):
  - Follow the same pattern at lower urgency — the run records share candidate 2's shape and should declare once it is pinned.
- **What stays text: error results, deliberately.**
  - A refusal is a sentence with a code (`NR-NOT-FOUND`, gate FAIL / SUSPICIOUS verdicts, the GGUF-base refusal).
  - The compact-JSON error body already carries the machine-readable code; forcing the message into a schema would spend the schema budget where no client needs more shape.
  - The `isError` flag already carries the machine-readable part.

## 6. Gaps summary — the backlog this doc creates, ordered by value

- **1. No annotations on any of the 13 tools. — CLOSED 2026-12-11 on `pax/netorare-mcp-features-20261211`** (all 13 carry the §3 profiles; live probe 13/13).
  - The spec defaults (readOnly F, destructive T, idempotent F, openWorld T) present all nine pure reads — census, plan, verify, record reads — as destructive open-world writes, and make `finetune_run`, a real GPU job, indistinguishable from `job_list`.
  - A client that auto-approves read-only tools, or warns on destructive ones, gets exactly the wrong signal on every tool this server offers.
  - Fix: set the §3 profiles in `tool_definitions` (`src/server.rs`) — two blanket profiles plus the manifest-create variant. Declaration only, no behaviour change.
- **2. `instructions` is one 2,017-char line. — CLOSED 2026-12-11 on the feature branch** (live probe: 1,823 chars, first line 191).
  - The content is right and the total fits the 2,048 ceiling, but the first-line-250 display rule truncates it mid-description, before any gate rule or refusal semantics.
  - Fix: replace the `INSTRUCTIONS` const with the §1 draft (1,823 chars, first line 191) — same rules, surveyed shape. One string, no surface change.
- **3. `outputSchema` declared on 0 of 13 tools and `structuredContent` returned by none. — CLOSED 2026-12-11 on the feature branch** (live probe: outputSchema 13/13, structuredContent on success results).
  - Clients must parse pretty-printed text to consume census results, run records, and provenance chains that other gates depend on.
  - Fix: emit `structuredContent` in `success_result` and declare schemas, census and run-record tools first (§5).
- **4. `prompts/list` and `resources/templates/list` answer `-32601` instead of empty lists. — CLOSED 2026-12-11 on the feature branch** (live probe: both answer empty lists).
  - The capabilities are honestly undeclared, so a strict client should not call them — but one that probes anyway meets an error where the era's convention is an empty result, and cannot distinguish "no prompts" from "broken server".
  - Fix: serve empty lists for both methods. Small, and it makes §4's no-surface verdict probeable as a list rather than an error.
- **Everything else probed needs no work:**
  - The capability declarations, including all three extensions (each verified backed in code and live)
  - The absence of completions, prompts, and logging
  - The single board resource and its `_meta.ui` link

## 7. Feature-wave addendum (2026-12-11)

- **Branch:** `pax/netorare-mcp-features-20261211` off main `8bd0e3c`, carrying this doc.
- **Tasks/Events assessment:** this doc names no concrete missing
  Tasks-extension piece — §2 verifies Tasks (`enable_tasks`,
  task-augmented run tools, `tasks/get` / `tasks/cancel`) and
  Events (poll delivery over the durable log) as already backed
  in code and live. The §1 draft deliberately drops Tasks/Events
  mechanics from `instructions` as negotiation detail. Per the
  wave's discipline, no speculative Tasks work was built; the
  assessment is recorded here instead.
- **Battery:** baseline (main lineage) 113 passed / 0 failed;
  branch 116 passed / 0 failed; clippy and fmt clean on both.
- **/opt:** not refreshed — the branch is merge-ready only, no
  main landing was executed, so the installed server and its
  bespoke verify still describe main, by design.
