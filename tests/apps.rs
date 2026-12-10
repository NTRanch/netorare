//! The MCP Apps surface's protocol proof (SEP-1865).
//!
//! A scripted client drives the real binary over stdio through
//! two sessions against a fixture jobs root:
//! - Session A declares `io.modelcontextprotocol/ui` in its
//!   client capabilities: discover must advertise the extension
//!   back, the board must be listable and readable as a `ui://`
//!   resource with the Apps MIME type, and `model_census` must
//!   carry the `_meta.ui.resourceUri` link on its definition.
//! - Session B withholds the extension: `model_census` must
//!   still return the complete census as ordinary text —
//!   byte-identical to session A's. The App is an enhancement,
//!   never the only path.
//!
//! Plus adversarial reads: an unknown `ui://` URI is a typed
//! refusal, a URI-less read is refused at the guard, and a job
//! record carrying markup cannot break out of the board's
//! embedded JSON block.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use rmcp::ServerHandler;
use serde_json::{Value, json};

use netorare::app;
use netorare::server::NetorareServer;

const TIMEOUT: Duration = Duration::from_secs(60);

// ---------- fixture state ----------

fn fixture_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("netorare-apps-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// One job on file (`job-alpha`, carrying a markup payload in
/// its status), one registry entry, and one model artefact at
/// the root the board censuses.
fn build_fixture(tag: &str) -> PathBuf {
    let root = fixture_root(tag);
    let record = json!({
        "format": "netorare-run-record/1",
        "job_id": "job-alpha",
        "track": "lora",
        "status": "</script><script>alert(1)</script>",
        "gates": [],
    });
    write(
        &root.join("jobs").join("job-alpha").join("record.json"),
        &serde_json::to_string_pretty(&record).unwrap(),
    );
    let entry = json!({
        "format": "netorare-artefact/1",
        "artefact": "alpha-out.gguf",
        "job_id": "job-alpha",
        "serving_eligible": false,
    });
    write(&root.join("registry.jsonl"), &format!("{entry}\n"));
    write(&root.join("alpha.gguf"), "GGUF fixture bytes");
    root
}

// ---------- scripted client ----------

struct Session {
    stdin: std::process::ChildStdin,
    lines: mpsc::Receiver<String>,
    next_id: i64,
    _child: Child,
}

fn spawn_server(root: &Path) -> Session {
    let mut child = Command::new(env!("CARGO_BIN_EXE_netorare"))
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", root)
        .env("NETORARE_JOBS_DIR", root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn netorare");
    let stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx.send(line.clone()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    Session {
        stdin,
        lines: rx,
        next_id: 0,
        _child: child,
    }
}

fn meta(client_capabilities: Value) -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": client_capabilities,
    })
}

impl Session {
    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut line = serde_json::to_string(&frame).unwrap();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).unwrap();
        self.stdin.flush().unwrap();
        loop {
            let line = self
                .lines
                .recv_timeout(TIMEOUT)
                .unwrap_or_else(|_| panic!("no response to {method} within {TIMEOUT:?}"));
            let frame: Value = serde_json::from_str(&line).expect("response is JSON");
            if frame.get("id").and_then(Value::as_i64) == Some(id) {
                return frame;
            }
        }
    }

    fn discover(&mut self, client_capabilities: Value) -> Value {
        let frame = self.rpc(
            "server/discover",
            json!({"_meta": meta(client_capabilities)}),
        );
        assert!(frame.get("result").is_some(), "discover failed: {frame}");
        frame["result"].clone()
    }

    /// The backing tool's raw text result — the degradation
    /// comparison is on these bytes, not on parsed JSON.
    fn call_model_census(&mut self, root: &Path, client_capabilities: &Value) -> String {
        let frame = self.rpc(
            "tools/call",
            json!({
                "name": "model_census",
                "arguments": {"root": root.display().to_string()},
                "_meta": meta(client_capabilities.clone()),
            }),
        );
        let result = frame
            .get("result")
            .unwrap_or_else(|| panic!("no result: {frame}"));
        assert_ne!(
            result.get("isError").and_then(Value::as_bool),
            Some(true),
            "model_census errored: {frame}"
        );
        result["content"][0]["text"]
            .as_str()
            .expect("text content")
            .to_string()
    }
}

// ---------- validation half ----------

#[test]
fn capabilities_advertise_the_apps_extension() {
    let server = NetorareServer::new();
    let info = server.get_info();
    let caps = &info.capabilities;
    assert!(caps.tools.is_some(), "tools capability kept");
    assert!(caps.resources.is_some(), "resources capability added");
    let extensions = caps.extensions.as_ref().expect("extensions advertised");
    let ui = extensions
        .get(app::UI_EXTENSION_ID)
        .expect("Apps extension advertised");
    assert_eq!(ui["mimeTypes"], json!([app::APP_MIME_TYPE]));
}

#[test]
fn board_renders_the_fixture_state() {
    let root = build_fixture("render");
    // SAFETY: this test process is the only in-process render;
    // the protocol tests set the same variable per child.
    unsafe {
        std::env::set_var("NETORARE_JOBS_DIR", &root);
    }
    let html = app::render_board().expect("render");
    assert!(html.contains("Model census + job board"), "page title");
    assert!(html.contains("alpha.gguf"), "model in payload");
    assert!(html.contains("\"job_id\":\"job-alpha\""), "job in payload");
    assert!(html.contains("alpha-out.gguf"), "registry entry in payload");
    assert!(
        !html.contains("src=\"http"),
        "no external resources: the CSP promise is kept by construction"
    );
    // The fixture job's status is a markup payload: it must not
    // close the embedded JSON block.
    assert_eq!(html.matches("</script>").count(), 2);
    assert!(html.contains("\\u003c/script>"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn apps_session_negotiates_fetches_and_falls_back() {
    let root = build_fixture("proto");
    let ui_caps = json!({
        "io.modelcontextprotocol/ui": {"mimeTypes": ["text/html;profile=mcp-app"]}
    });

    // Session A — the client declares the Apps extension.
    let mut a = spawn_server(&root);
    let discovered = a.discover(ui_caps.clone());
    let extensions = &discovered["capabilities"]["extensions"];
    assert_eq!(
        extensions["io.modelcontextprotocol/ui"]["mimeTypes"],
        json!(["text/html;profile=mcp-app"]),
        "discover advertises the Apps extension: {discovered}"
    );
    assert!(
        discovered["capabilities"]["resources"].is_object(),
        "resources capability advertised"
    );

    let frame = a.rpc("resources/list", json!({"_meta": meta(ui_caps.clone())}));
    let resources = frame["result"]["resources"]
        .as_array()
        .expect("resources array");
    assert_eq!(resources.len(), 1, "exactly the board resource");
    let resource = &resources[0];
    assert_eq!(resource["uri"], app::BOARD_URI);
    assert_eq!(resource["mimeType"], app::APP_MIME_TYPE);
    assert_eq!(
        resource["_meta"]["ui"]["csp"]["connectDomains"],
        json!([]),
        "resource _meta.ui carries the no-external-origins CSP"
    );
    assert_eq!(resource["_meta"]["ui"]["permissions"], json!({}));

    let frame = a.rpc(
        "resources/read",
        json!({"uri": app::BOARD_URI, "_meta": meta(ui_caps.clone())}),
    );
    let contents = frame["result"]["contents"]
        .as_array()
        .expect("contents array");
    assert_eq!(contents.len(), 1);
    assert_eq!(contents[0]["mimeType"], app::APP_MIME_TYPE);
    let html = contents[0]["text"].as_str().expect("html text");
    assert!(html.contains("alpha.gguf"), "board renders live data");
    assert!(html.contains("id=\"board-data\""), "payload block present");

    let frame = a.rpc("tools/list", json!({"_meta": meta(ui_caps.clone())}));
    let tools = frame["result"]["tools"].as_array().expect("tools array");
    let census_tool = tools
        .iter()
        .find(|t| t["name"] == "model_census")
        .expect("model_census served");
    assert_eq!(
        census_tool["_meta"]["ui"]["resourceUri"],
        app::BOARD_URI,
        "the backing tool's definition links its App resource"
    );

    let census_a = a.call_model_census(&root, &ui_caps);
    let parsed: Value = serde_json::from_str(&census_a).expect("census text is JSON");
    assert_eq!(
        parsed["entries"][0]["path"],
        json!(root.join("alpha.gguf").display().to_string())
    );
    drop(a);

    // Session B — the client withholds the extension entirely.
    let mut b = spawn_server(&root);
    b.discover(json!({}));
    let census_b = b.call_model_census(&root, &json!({}));
    assert_eq!(
        census_a, census_b,
        "the text census is byte-identical with and without the extension"
    );
    drop(b);
    let _ = std::fs::remove_dir_all(&root);
}

// ---------- adversarial half ----------

#[test]
fn unknown_resource_read_is_a_typed_refusal() {
    let root = build_fixture("refusal");
    let mut s = spawn_server(&root);
    s.discover(json!({}));
    let frame = s.rpc(
        "resources/read",
        json!({"uri": "ui://netorare/nope", "_meta": meta(json!({}))}),
    );
    let error = frame.get("error").expect("error frame");
    assert_eq!(error["code"], -32602, "invalid params: {frame}");
    assert!(
        error["message"]
            .as_str()
            .unwrap_or("")
            .contains("unknown resource"),
        "message names the refusal: {frame}"
    );
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn read_without_uri_is_refused_at_the_guard() {
    let root = build_fixture("guard");
    let mut s = spawn_server(&root);
    s.discover(json!({}));
    let frame = s.rpc("resources/read", json!({"_meta": meta(json!({}))}));
    let error = frame.get("error").expect("error frame");
    assert_eq!(error["code"], -32602, "guard params error: {frame}");
    assert_eq!(error["message"], "resources/read requires a uri");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}
