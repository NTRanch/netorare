//! The MCP Apps surface (SEP-1865, `io.modelcontextprotocol/ui`).
//!
//! One read-only App: the model census + job board. The server
//! advertises the Apps extension in its capabilities, declares
//! the board as an ordinary `ui://` resource carrying the Apps
//! MIME type, and links it from `model_census` via the tool's
//! `_meta.ui.resourceUri`. The HTML is a single self-contained
//! file (no external origins — the resource's `_meta.ui.csp`
//! allows none) rendered at read time from live snapshots of
//! the server's own read tools: `fleet_census`,
//! `model_census`, `artefact_registry`, `job_list`, and
//! `job_show` for the newest job. When a host's bridge answers,
//! the page can refresh its job list by calling `job_list`
//! through the host.
//!
//! Render bound (the pilot's `live: false` equivalent): a
//! resource read only reads state Netorare itself owns — the
//! jobs root (`NETORARE_JOBS_DIR`) for the job board and
//! registry, and the model census over `NETORARE_MODELS_DIR`
//! when set, else over the jobs root. A read never starts a
//! job, never scans an artefact, and never walks outside
//! those roots.
//!
//! Graceful degradation is structural, not a fallback path:
//! every backing tool keeps returning its complete result as
//! ordinary text whether or not the client declared the
//! extension. The App is an enhancement for hosts that render
//! it, never the only path to the data.
//!
//! Bloch: this surface lives strictly inside the NTRanch tree
//! and renders only Netorare's own NSFW-fleet state; nothing
//! here crosses to the SFW side.

use rmcp::model::{MetaObject, Resource};
use serde_json::{Map, Value, json};

use crate::tools;

/// The Apps extension identifier (SEP-1865).
pub const UI_EXTENSION_ID: &str = "io.modelcontextprotocol/ui";

/// The one Apps resource this server serves.
pub const BOARD_URI: &str = "ui://netorare/model-census-board";

/// The Apps profile MIME type the board is served as.
pub const APP_MIME_TYPE: &str = "text/html;profile=mcp-app";

/// The settings object advertised for the extension: the MIME
/// types this server can serve as Apps.
pub fn extension_settings() -> Map<String, Value> {
    let mut settings = Map::new();
    settings.insert(
        "mimeTypes".to_string(),
        json!(["text/html;profile=mcp-app"]),
    );
    settings
}

/// The resource-level `_meta` for the board: the Apps `ui`
/// object. The page is fully self-contained, so the CSP allows
/// no external origins of any kind and no host permissions are
/// requested.
pub fn resource_ui_meta() -> MetaObject {
    let mut meta = MetaObject::new();
    meta.insert(
        "ui".to_string(),
        json!({
            "csp": {
                "connectDomains": [],
                "resourceDomains": [],
                "frameDomains": [],
                "baseUriDomains": [],
            },
            "permissions": {},
        }),
    );
    meta
}

/// The tool-level `_meta` linking a tool to its App resource.
pub fn tool_ui_meta() -> MetaObject {
    let mut meta = MetaObject::new();
    meta.insert("ui".to_string(), json!({"resourceUri": BOARD_URI}));
    meta
}

/// The board as a listable resource.
pub fn board_resource() -> Resource {
    let mut resource = Resource::new(BOARD_URI, "model-census-board");
    resource.title = Some("Model census + job board".to_string());
    resource.description = Some(
        "Netorare's model census and job board rendered as an MCP App: model \
         artefacts with their GGUF intake state, the artefact registry's \
         provenance entries, and the job list with the newest job's full \
         record. The same data is available as ordinary text from the \
         model_census, artefact_registry, job_list, job_show, and \
         fleet_census tools."
            .to_string(),
    );
    resource.mime_type = Some(APP_MIME_TYPE.to_string());
    resource.meta = Some(resource_ui_meta());
    resource
}

/// The root the board's model census reads: `NETORARE_MODELS_DIR`
/// when set, else `models_dir` in the XDG config file (see
/// [`crate::config`]), else the jobs root (the artefact tree
/// Netorare itself owns).
fn models_root() -> String {
    if let Ok(dir) = std::env::var("NETORARE_MODELS_DIR")
        && !dir.is_empty()
    {
        return dir;
    }
    if let Some(dir) = crate::config::get().models_dir {
        return dir.display().to_string();
    }
    crate::jobs::jobs_root().display().to_string()
}

/// One backing tool's snapshot for the payload: its result, or
/// an `{"error": …}` object naming the failure — a board over
/// partial state renders what it has and says what it lacks,
/// exactly as the tools themselves report it.
fn snapshot(name: &str, args: &Value) -> Value {
    match tools::dispatch(name, args) {
        Ok(payload) => payload,
        Err(failure) => json!({"error": {"code": failure.code, "message": failure.message}}),
    }
}

/// Render the board HTML from live snapshots of the backing
/// tools, taken at read time.
pub fn render_board() -> Result<String, String> {
    let fleet = snapshot("fleet_census", &json!({}));
    let models = snapshot("model_census", &json!({"root": models_root()}));
    let registry = snapshot("artefact_registry", &json!({}));
    let jobs = snapshot("job_list", &json!({}));
    // The newest job's full record rides along via job_show;
    // with no jobs on file the board says so instead of failing.
    let newest = jobs["jobs"]
        .as_array()
        .and_then(|list| list.first())
        .and_then(|job| job["job_id"].as_str())
        .map(|job_id| snapshot("job_show", &json!({"job_id": job_id})));
    let payload = json!({
        "fleet": fleet,
        "models": models,
        "registry": registry,
        "jobs": jobs,
        "newest_job": newest,
        "generated_by": "netorare model-census-board (MCP Apps)",
    });
    Ok(embed_payload(&payload))
}

/// Embed a JSON payload in the page. The payload rides in an
/// `application/json` script block; `<` is escaped so a job id,
/// artefact path, or verdict string can never close the block
/// early.
fn embed_payload(payload: &Value) -> String {
    let raw = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
    let safe = raw.replace('<', "\\u003c");
    PAGE.replace("__BOARD_PAYLOAD__", &safe)
}

const PAGE: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Netorare — model census + job board</title>
<style>
  body { font-family: system-ui, sans-serif; margin: 1rem; color: #1a1a1a; }
  h1 { font-size: 1.15rem; margin: 0 0 .25rem; }
  h2 { font-size: 1rem; margin: 1.1rem 0 .4rem; }
  .sub { color: #555; font-size: .85rem; margin-bottom: .75rem; }
  .chips { display: flex; flex-wrap: wrap; gap: .4rem; margin-bottom: .9rem; }
  .chip { border: 1px solid #bbb; border-radius: 999px; padding: .15rem .6rem; font-size: .8rem; }
  table { border-collapse: collapse; width: 100%; font-size: .85rem; }
  th, td { border-bottom: 1px solid #ddd; text-align: left; padding: .3rem .45rem; vertical-align: top; }
  .state-hard-excluded { color: #b3261e; }
  .state-unscanned { color: #9a6a00; }
  .empty { color: #146c2e; font-size: .85rem; }
  pre { font-size: .78rem; white-space: pre-wrap; word-break: break-word; }
</style>
</head>
<body>
<h1>Model census + job board</h1>
<div class="sub" id="sub">Loading board…</div>
<div class="chips" id="areas"></div>
<h2>Models</h2>
<table>
  <thead><tr><th>Path</th><th>Kind</th><th>Bytes</th><th>Intake state</th></tr></thead>
  <tbody id="models"></tbody>
</table>
<h2>Jobs</h2>
<table>
  <thead><tr><th>Job</th><th>Track</th><th>Status</th></tr></thead>
  <tbody id="jobs"></tbody>
</table>
<h2>Artefact registry</h2>
<table>
  <thead><tr><th>Artefact</th><th>Job</th><th>Serving eligible</th></tr></thead>
  <tbody id="registry"></tbody>
</table>
<h2>Newest job — full record</h2>
<div id="newest"></div>
<script type="application/json" id="board-data">__BOARD_PAYLOAD__</script>
<script>
"use strict";
function esc(s) {
  return String(s == null ? "" : s).replace(/[&<>"']/g, function (c) {
    return {"&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;"}[c];
  });
}
function render(payload) {
  var fleet = payload.fleet || {};
  var models = payload.models || {};
  var entries = models.entries || [];
  document.getElementById("sub").textContent =
    entries.length + " model artefacts · root " + (models.root || "") +
    " · jobs root " + ((payload.jobs || {}).jobs_root || "");
  var chips = document.getElementById("areas");
  chips.innerHTML = "";
  (fleet.areas || []).forEach(function (a) {
    var span = document.createElement("span");
    span.className = "chip";
    span.textContent = a.area + ": " + a.v0_state;
    chips.appendChild(span);
  });
  var tbody = document.getElementById("models");
  tbody.innerHTML = "";
  entries.forEach(function (e) {
    var tr = document.createElement("tr");
    tr.innerHTML =
      "<td>" + esc(e.path) + "</td><td>" + esc(e.kind) + "</td>" +
      "<td>" + esc(e.bytes) + "</td>" +
      '<td class="state-' + esc(e.intake_state) + '">' + esc(e.intake_state) + "</td>";
    tbody.appendChild(tr);
  });
  var jobs = document.getElementById("jobs");
  jobs.innerHTML = "";
  ((payload.jobs || {}).jobs || []).forEach(function (j) {
    var tr = document.createElement("tr");
    tr.innerHTML =
      "<td>" + esc(j.job_id) + "</td><td>" + esc(j.track) + "</td><td>" + esc(j.status) + "</td>";
    jobs.appendChild(tr);
  });
  var reg = document.getElementById("registry");
  reg.innerHTML = "";
  ((payload.registry || {}).entries || []).forEach(function (e) {
    var tr = document.createElement("tr");
    tr.innerHTML =
      "<td>" + esc(e.artefact || e.path || "") + "</td><td>" + esc(e.job_id || "") + "</td>" +
      "<td>" + esc(e.serving_eligible) + "</td>";
    reg.appendChild(tr);
  });
  var newest = document.getElementById("newest");
  if (payload.newest_job) {
    var pre = document.createElement("pre");
    pre.textContent = JSON.stringify(payload.newest_job, null, 2);
    newest.innerHTML = "";
    newest.appendChild(pre);
  } else {
    newest.innerHTML = '<div class="empty">No jobs on file.</div>';
  }
}
var initial = JSON.parse(document.getElementById("board-data").textContent);
render(initial);
// MCP Apps bridge (SEP-1865): when a host renders this page, it
// answers ui/initialize over postMessage; the app may then ask
// the host to call job_list and push the fresh result back as
// ui/notifications/tool-result. If no host answers, the
// embedded snapshot above stands — degradation is the default.
(function () {
  if (window.parent === window) return;
  var nextId = 1;
  var pending = {};
  window.addEventListener("message", function (ev) {
    var msg = ev.data;
    if (!msg || msg.jsonrpc !== "2.0") return;
    if (msg.id != null && pending[msg.id]) {
      var done = pending[msg.id];
      delete pending[msg.id];
      done(msg.result);
    } else if (msg.method === "ui/notifications/tool-result") {
      var content = (msg.params && msg.params.content) || [];
      for (var i = 0; i < content.length; i++) {
        if (content[i].type === "text") {
          try {
            var parsed = JSON.parse(content[i].text);
            if (parsed.jobs) { initial.jobs = parsed; render(initial); }
          } catch (e) { /* keep the embedded snapshot */ }
        }
      }
    }
  });
  function send(method, params) {
    return new Promise(function (resolve) {
      var id = nextId++;
      pending[id] = resolve;
      window.parent.postMessage({jsonrpc: "2.0", id: id, method: method, params: params}, "*");
    });
  }
  send("ui/initialize", {
    protocolVersion: "2026-01-26",
    appInfo: {name: "netorare-model-census-board", version: "1"},
    appCapabilities: {}
  }).then(function () {
    return send("tools/call", {name: "job_list", arguments: {}});
  }).then(function (result) {
    var content = (result && result.content) || [];
    for (var i = 0; i < content.length; i++) {
      if (content[i].type === "text") {
        try {
          var parsed = JSON.parse(content[i].text);
          if (parsed.jobs) { initial.jobs = parsed; render(initial); }
        } catch (e) { /* keep the embedded snapshot */ }
      }
    }
  }).catch(function () { /* embedded snapshot stands */ });
})();
</script>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_cannot_close_the_script_block() {
        let payload = json!({"x": "</script><script>alert(1)</script>"});
        let page = embed_payload(&payload);
        // The only literal closing script tags are the template's own two.
        assert_eq!(page.matches("</script>").count(), 2);
        assert!(page.contains("\\u003c/script>"));
    }

    #[test]
    fn board_resource_carries_the_apps_shape() {
        let resource = board_resource();
        assert_eq!(resource.uri, BOARD_URI);
        assert_eq!(resource.mime_type.as_deref(), Some(APP_MIME_TYPE));
        let meta = resource.meta.expect("resource _meta");
        let ui = meta.get("ui").expect("ui object");
        assert_eq!(ui["csp"]["connectDomains"], json!([]));
        assert_eq!(ui["csp"]["resourceDomains"], json!([]));
        assert_eq!(ui["csp"]["frameDomains"], json!([]));
        assert_eq!(ui["csp"]["baseUriDomains"], json!([]));
        assert_eq!(ui["permissions"], json!({}));
    }

    #[test]
    fn extension_settings_name_the_apps_mime_type() {
        let settings = extension_settings();
        assert_eq!(settings["mimeTypes"], json!([APP_MIME_TYPE]));
    }
}
