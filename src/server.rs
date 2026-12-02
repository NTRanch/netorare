//! The rmcp server: tool surface and handler dispatch.
//!
//! Netorare is born on the fleet's standardized pattern
//! (D-113, proven in ardor and boudoir): rmcp owns the
//! envelope, the era guard (see `guard.rs`) owns the
//! stdio front door, and this type owns the tools.
//! Domain work lives in `tools.rs`.
//!
//! Modern-only posture lives in two places: the era
//! guard refuses `initialize` before the SDK sees it,
//! and [`ServerHandler::supported_protocol_versions`]
//! pins this handler to 2026-07-28, so `server/discover`
//! advertises exactly one version and the SDK validates
//! every request's `_meta` against it.
//!
//! Failure taxonomy (fleet-wide): params failures
//! return as protocol errors (`-32602`); domain
//! failures — refusals, missing state — return as
//! `isError` content carrying the stable code as
//! compact JSON. Success payloads are pretty JSON text.

use std::borrow::Cow;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    InitializeResult, ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities,
    Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Value, json};

use crate::tools;

const INSTRUCTIONS: &str = "Netorare — the NTRanch NSFW fleet's model-alignment server, \
    twilight's NSFW sibling. It aligns the fleet's model-modification work — abliteration, \
    fine-tuning, LoRA training and management, skills, and tool-call alignment — so one \
    surface can work on any aspect of the NSFW fleet's models. The v0 surface is honest \
    about its state: census and plan tools are live (fleet_census, model_census, \
    alignment_plan, netorare_info); every mutating run (abliteration_run, finetune_run, \
    lora_train) is a specified typed refusal (NR-GATED) until its run lane lands. The GGUF \
    intake gate binds every artefact: gguf-radar scan before first load, the 2026-11 \
    poisoned repos hard-excluded by name. Runs are primo-local only, and every output \
    artefact records full provenance before it is usable. Rose serves; Netorare aligns. \
    NSFW-side only: nothing here crosses to the SFW side.";

fn s() -> Value {
    json!({"type": "string"})
}

/// Build one schema object from (name, schema) pairs + required.
fn schema(props: &[(&str, Value)], required: &[&str]) -> serde_json::Map<String, Value> {
    let mut map = serde_json::Map::new();
    map.insert("type".to_string(), json!("object"));
    let mut properties = serde_json::Map::new();
    for (name, prop) in props {
        properties.insert((*name).to_string(), prop.clone());
    }
    map.insert("properties".to_string(), Value::Object(properties));
    if !required.is_empty() {
        map.insert(
            "required".to_string(),
            Value::Array(required.iter().map(|r| json!(r)).collect()),
        );
    }
    map.insert("additionalProperties".to_string(), json!(false));
    map
}

/// The tool catalog: hand-written raw schemas (no
/// schemars), one entry per tool in `tools::dispatch`.
fn tool_definitions() -> Vec<Tool> {
    let specs: Vec<(&str, &str, serde_json::Map<String, Value>)> = vec![
        (
            "netorare_info",
            "Server identity, version, the five alignment areas, and the honest live/gated state of the v0 surface.",
            schema(&[], &[]),
        ),
        (
            "fleet_census",
            "The alignment map of record: the five domain areas (abliteration, fine_tuning, lora, skills, tool_calls), each area's estate home, Netorare's role, its v0 state, and the intake and serving laws.",
            schema(&[], &[]),
        ),
        (
            "model_census",
            "Read-only census of model artefacts under `root` (one level of subdirectories): path, kind, size, and GGUF intake state (unscanned | hard-excluded | not-a-gguf). Presence is never clearance: the census loads nothing.",
            schema(&[("root", s())], &["root"]),
        ),
        (
            "alignment_plan",
            "The gated plan for one alignment operation: area (abliteration | fine_tuning | lora | skills | tool_calls) and target. Executes nothing; names the steps, gates, and provenance a run must satisfy.",
            schema(&[("area", s()), ("target", s())], &["area", "target"]),
        ),
        (
            "abliteration_run",
            "SPECIFIED, GATED: run an abliteration pass on a model artefact. In v0 this is a typed refusal (NR-GATED) naming its gates — GGUF intake scan and a named run lane. It does not execute.",
            schema(&[("target", s())], &["target"]),
        ),
        (
            "finetune_run",
            "SPECIFIED, GATED: run a fine-tune against a base artefact. In v0 this is a typed refusal (NR-GATED) naming its gates — GGUF intake scan and a named run lane. It does not execute.",
            schema(&[("target", s())], &["target"]),
        ),
        (
            "lora_train",
            "SPECIFIED, GATED: train a LoRA adapter against a base artefact. In v0 this is a typed refusal (NR-GATED) naming its gates — GGUF intake scan and a named training lane. It does not execute.",
            schema(&[("target", s())], &["target"]),
        ),
    ];
    specs
        .into_iter()
        .map(|(name, description, input_schema)| {
            let mut tool = Tool::default();
            tool.name = name.into();
            tool.description = Some(description.into());
            tool.input_schema = Arc::new(input_schema);
            tool
        })
        .collect()
}

use std::sync::Arc;

/// The server handler. Stateless in v0: the census
/// reads the filesystem per call and the plans are
/// pure, so no session state exists to guard.
#[derive(Default)]
pub struct NetorareServer;

impl NetorareServer {
    pub fn new() -> Self {
        Self
    }
}

impl ServerHandler for NetorareServer {
    fn get_info(&self) -> InitializeResult {
        let mut server_info = Implementation::default();
        server_info.name = "netorare".to_string();
        server_info.version = env!("CARGO_PKG_VERSION").to_string();
        let mut info = InitializeResult::default();
        info.protocol_version = ProtocolVersion::V_2026_07_28;
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info.server_info = server_info;
        info.instructions = Some(INSTRUCTIONS.to_string());
        info
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&[ProtocolVersion::V_2026_07_28])
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult {
            tools: tool_definitions(),
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = request.name.to_string();
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        let outcome =
            tokio::task::spawn_blocking(move || tools::dispatch(&name, &arguments)).await;
        match outcome {
            Ok(Ok(payload)) => Ok(CallToolResult::success(vec![ContentBlock::text(
                serde_json::to_string_pretty(&payload).unwrap_or_default(),
            )])
            .into()),
            Ok(Err(failure)) if failure.is_params => {
                Err(ErrorData::invalid_params(failure.message, None))
            }
            Ok(Err(failure)) => Ok(CallToolResult::error(vec![ContentBlock::text(
                serde_json::to_string(&json!({
                    "error": {"code": failure.code, "message": failure.message}
                }))
                .unwrap_or_default(),
            )])
            .into()),
            Err(join) => Err(ErrorData::internal_error(
                format!("tool task failed: {join}"),
                None,
            )),
        }
    }
}
