//! The MCP Tasks surface's protocol proof (SEP-2663).
//!
//! A scripted client drives the real binary over stdio
//! against a fixture jobs root whose fine-tune job is the
//! gate-stack battery's clean path (tiny valid safetensors
//! base, a real dataset manifest, a `torch_script` writer,
//! a stub model-gate that passes):
//!
//! - a client declaring `io.modelcontextprotocol/tasks`
//!   sees the extension advertised on discover, calls
//!   `finetune_run` and gets a task handle, polls it to
//!   `completed`, and finds the run record in the terminal
//!   payload — the same record `job_show` reads back and
//!   the jobs root holds on disk. The task is a handle over
//!   the same job, not a parallel universe;
//! - refusal parity: the spec refusals the engine produces
//!   before a job exists are protocol errors at create
//!   time and create no task; the one refusal the engine
//!   raises after allocation (no `dataset_manifest`) lands
//!   as the task's `failed` payload with the same code and
//!   message;
//! - a client that withholds the extension gets the
//!   synchronous result, unchanged;
//! - cancellation is cooperative: a cancel that lands
//!   mid-run is acknowledged and the engine's outcome
//!   stands; `tasks/update` refuses naming the actual
//!   state (no netorare task awaits input); unknown task
//!   ids refuse as invalid params on all three operations.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rmcp::ServerHandler;
use serde_json::{Value, json};

use netorare::server::NetorareServer;

const TIMEOUT: Duration = Duration::from_secs(60);
const POLL_TIMEOUT: Duration = Duration::from_secs(180);

// ---------- fixture state ----------

fn fixture_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("netorare-tasks-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn write_exec(path: &Path, body: &str) {
    write(path, body);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// The tiny valid safetensors fixture (one F32 element) —
/// the gate-stack battery's bytes.
fn valid_safetensors() -> Vec<u8> {
    let header = br#"{"w":{"dtype":"F32","shape":[1],"data_offsets":[0,4]}}"#;
    let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
    bytes.extend_from_slice(header);
    bytes.extend_from_slice(&[0, 0, 0, 0]);
    bytes
}

/// One runnable fine-tune job on file: base, dataset
/// manifest, writer script (optionally slow), stub gate.
/// Returns (jobs root, spec).
fn build_fixture(tag: &str, slow_writer: bool) -> (PathBuf, Value) {
    let root = fixture_root(tag);
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();

    let base_path = work.join("base.safetensors");
    std::fs::write(&base_path, valid_safetensors()).unwrap();
    let base_hash = netorare::census::sha256_file(&base_path).unwrap();

    let data_dir = work.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(data_dir.join("train.txt"), b"estate-owned training text").unwrap();
    let manifest =
        netorare::dataset::create_manifest(&data_dir, &json!({"source": "tasks-wire"})).unwrap();
    let manifest_path = work.join("manifest.json");
    netorare::jobs::write_json(&manifest_path, &manifest).unwrap();

    let hex: String = valid_safetensors()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let sleep = if slow_writer {
        "import time\ntime.sleep(6)\n"
    } else {
        ""
    };
    let writer = work.join("writer.py");
    write_exec(
        &writer,
        &format!(
            "import sys\n{sleep}data = bytes.fromhex('{hex}')\nopen(sys.argv[1] + '/adapter.safetensors', 'wb').write(data)\n"
        ),
    );
    let gate = work.join("stub_gate.py");
    write_exec(
        &gate,
        "import json\nprint(json.dumps({'verdict': 'PASS'}))\n",
    );

    let out_dir = work.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let spec = json!({
        "format": "netorare-job/1",
        "track": "finetune",
        "name": format!("tasks-wire-{tag}"),
        "base_artefact": base_path.display().to_string(),
        "base_pin_sha256": base_hash,
        "dataset_manifest": manifest_path.display().to_string(),
        "device": {"kind": "cpu"},
        "adapter": {"kind": "torch_script",
                    "params": {"script": writer.display().to_string(),
                               "args": [out_dir.display().to_string()]}},
        "output_dir": out_dir.display().to_string(),
        "gates": [],
    });
    (root, spec)
}

fn gate_program(root: &Path) -> PathBuf {
    root.join("work").join("stub_gate.py")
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
        .env("NETORARE_MODEL_GATE", gate_program(root))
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

fn tasks_caps() -> Value {
    json!({"extensions": {"io.modelcontextprotocol/tasks": {}}})
}

fn plain_caps() -> Value {
    json!({})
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

    fn call(&mut self, name: &str, arguments: Value, caps: &Value) -> Value {
        self.rpc(
            "tools/call",
            json!({"name": name, "arguments": arguments, "_meta": meta(caps.clone())}),
        )
    }

    fn task_call(&mut self, name: &str, arguments: Value) -> Value {
        self.call(name, arguments, &tasks_caps())
    }

    fn get_task(&mut self, task_id: &str) -> Value {
        self.rpc(
            "tasks/get",
            json!({"taskId": task_id, "_meta": meta(tasks_caps())}),
        )
    }

    /// Poll `tasks/get` until the task reaches a terminal
    /// state; returns the terminal frame.
    fn poll_until_terminal(&mut self, task_id: &str) -> Value {
        let deadline = Instant::now() + POLL_TIMEOUT;
        loop {
            let frame = self.get_task(task_id);
            let status = frame["result"]["status"].as_str().unwrap_or_default();
            if matches!(status, "completed" | "failed" | "cancelled") {
                return frame;
            }
            assert!(
                Instant::now() < deadline,
                "task {task_id} still {status} after {POLL_TIMEOUT:?}"
            );
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

/// The run record inside a completed task's terminal
/// payload: the inlined `CallToolResult`'s text, parsed.
fn terminal_record(frame: &Value) -> Value {
    let result = &frame["result"]["result"];
    assert_ne!(
        result.get("isError").and_then(Value::as_bool),
        Some(true),
        "terminal result is an error: {frame}"
    );
    let text = result["content"][0]["text"].as_str().expect("text content");
    serde_json::from_str(text).expect("record parses")
}

// ---------- validation half ----------

#[test]
fn capabilities_advertise_tasks_and_apps_extensions() {
    let server = NetorareServer::new();
    let info = server.get_info();
    let caps = &info.capabilities;
    assert!(caps.tools.is_some(), "tools capability kept");
    assert!(caps.resources.is_some(), "resources capability kept");
    assert!(caps.supports_tasks(), "tasks extension advertised");
    let extensions = caps.extensions.as_ref().expect("extensions advertised");
    assert!(
        extensions.get(netorare::app::UI_EXTENSION_ID).is_some(),
        "Apps extension still advertised alongside tasks"
    );
}

#[test]
fn discover_advertises_the_tasks_extension() {
    let (root, _spec) = build_fixture("discover", false);
    let mut session = spawn_server(&root);
    let result = session.discover(tasks_caps());
    let extensions = &result["capabilities"]["extensions"];
    assert!(
        extensions["io.modelcontextprotocol/tasks"].is_object(),
        "discover must advertise the tasks extension: {result}"
    );
    assert!(
        extensions["io.modelcontextprotocol/ui"].is_object(),
        "discover must keep advertising the Apps extension: {result}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

// ---------- adversarial half ----------

#[test]
fn task_lifecycle_end_to_end() {
    let (root, spec) = build_fixture("lifecycle", false);
    let mut session = spawn_server(&root);
    session.discover(tasks_caps());

    let frame = session.task_call("finetune_run", json!({"spec": spec}));
    assert_eq!(frame["result"]["resultType"], "task", "{frame}");
    assert_eq!(frame["result"]["status"], "working", "{frame}");
    let task_id = frame["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_string();
    assert!(task_id.starts_with("task-"), "task id shape: {task_id}");
    // The advertised handle terms ride the create result.
    assert_eq!(frame["result"]["ttlMs"], 86_400_000, "{frame}");
    assert_eq!(frame["result"]["pollIntervalMs"], 5_000, "{frame}");

    let terminal = session.poll_until_terminal(&task_id);
    assert_eq!(terminal["result"]["status"], "completed", "{terminal}");
    let record = terminal_record(&terminal);
    assert_eq!(record["status"], "registered", "run record: {record}");
    let job_id = record["job_id"].as_str().expect("job id").to_string();

    // The same job, through the job store's own read: the
    // handle and the store cannot disagree.
    let frame = session.call("job_show", json!({"job_id": job_id}), &tasks_caps());
    let shown: Value = serde_json::from_str(
        frame["result"]["content"][0]["text"]
            .as_str()
            .expect("text"),
    )
    .expect("job_show record parses");
    assert_eq!(shown["job_id"], record["job_id"]);
    assert_eq!(shown["status"], "registered");

    // And on disk, where job_list/job_show read it.
    let on_disk: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("jobs").join(&job_id).join("record.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(on_disk["job_id"], record["job_id"]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn refusal_parity_no_task_for_refused_calls() {
    let (root, spec) = build_fixture("parity", false);
    let mut session = spawn_server(&root);
    session.discover(tasks_caps());

    // No spec at all.
    let frame = session.task_call("finetune_run", json!({}));
    assert_eq!(frame["error"]["code"], -32602, "{frame}");
    assert!(
        frame["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("run tools take a job spec"),
        "{frame}"
    );
    assert!(
        frame.get("result").is_none(),
        "no task was created: {frame}"
    );

    // A spec the engine refuses before allocating.
    let mut no_name = spec.clone();
    no_name.as_object_mut().unwrap().remove("name");
    let frame = session.task_call("finetune_run", json!({"spec": no_name}));
    assert_eq!(frame["error"]["code"], -32602, "{frame}");
    assert_eq!(
        frame["error"]["message"], "job spec lacks a name",
        "{frame}"
    );

    // A foreign track.
    let mut foreign = spec.clone();
    foreign["track"] = json!("abliteration");
    let frame = session.task_call("finetune_run", json!({"spec": foreign}));
    assert_eq!(frame["error"]["code"], -32602, "{frame}");
    assert!(
        frame["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("this tool runs the finetune track"),
        "{frame}"
    );

    // None of the refusals allocated a job.
    assert!(
        !root.join("jobs").exists(),
        "refused calls must not allocate jobs"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn post_allocation_spec_refusal_lands_as_failed_task() {
    let (root, mut spec) = build_fixture("late-refusal", false);
    spec.as_object_mut().unwrap().remove("dataset_manifest");
    let mut session = spawn_server(&root);
    session.discover(tasks_caps());

    let frame = session.task_call("finetune_run", json!({"spec": spec}));
    assert_eq!(frame["result"]["resultType"], "task", "{frame}");
    let task_id = frame["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_string();

    // The engine raises this refusal after allocation, so
    // task mode carries it as the failed payload — same
    // code, same message as the synchronous protocol error.
    let terminal = session.poll_until_terminal(&task_id);
    assert_eq!(terminal["result"]["status"], "failed", "{terminal}");
    assert_eq!(terminal["result"]["error"]["code"], -32602, "{terminal}");
    assert_eq!(
        terminal["result"]["error"]["message"], "job spec lacks dataset_manifest",
        "{terminal}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn unnegotiated_client_gets_the_synchronous_result() {
    let (root, spec) = build_fixture("sync", false);
    let mut session = spawn_server(&root);
    session.discover(plain_caps());

    let frame = session.call("finetune_run", json!({"spec": spec}), &plain_caps());
    assert_eq!(frame["result"]["resultType"], "complete", "{frame}");
    let record: Value = serde_json::from_str(
        frame["result"]["content"][0]["text"]
            .as_str()
            .expect("text"),
    )
    .expect("record parses");
    assert_eq!(record["status"], "registered", "{record}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn cancel_mid_run_keeps_the_landed_outcome_and_update_refuses() {
    let (root, spec) = build_fixture("cancel", true);
    let mut session = spawn_server(&root);
    session.discover(tasks_caps());

    let frame = session.task_call("finetune_run", json!({"spec": spec}));
    let task_id = frame["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_string();

    // Wait until the engine has allocated the job: from
    // here the worker is provably inside the run (the slow
    // writer holds it for seconds), so the cancel lands
    // mid-execution, not in the pre-dispatch window.
    let jobs_dir = root.join("jobs");
    let deadline = Instant::now() + TIMEOUT;
    while !jobs_dir.exists() || std::fs::read_dir(&jobs_dir).unwrap().next().is_none() {
        assert!(Instant::now() < deadline, "job never allocated");
        std::thread::sleep(Duration::from_millis(100));
    }
    let frame = session.get_task(&task_id);
    assert_eq!(frame["result"]["status"], "working", "{frame}");

    // Update refuses, naming the actual state: no netorare
    // task awaits input.
    let frame = session.rpc(
        "tasks/update",
        json!({"taskId": task_id, "inputResponses": {}, "_meta": meta(tasks_caps())}),
    );
    assert_eq!(frame["error"]["code"], -32602, "{frame}");
    assert!(
        frame["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("is not awaiting input (status: working)"),
        "{frame}"
    );

    // The cancel is acknowledged; cooperatively, the
    // running engine's outcome stands.
    let frame = session.rpc(
        "tasks/cancel",
        json!({"taskId": task_id, "_meta": meta(tasks_caps())}),
    );
    assert!(frame.get("result").is_some(), "cancel failed: {frame}");
    let terminal = session.poll_until_terminal(&task_id);
    assert_eq!(terminal["result"]["status"], "completed", "{terminal}");
    let record = terminal_record(&terminal);
    assert_eq!(record["status"], "registered", "{record}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn unknown_task_ids_refuse_as_invalid_params() {
    let (root, _spec) = build_fixture("unknown", false);
    let mut session = spawn_server(&root);
    session.discover(tasks_caps());
    for (method, params) in [
        ("tasks/get", json!({"taskId": "task-999-999"})),
        (
            "tasks/update",
            json!({"taskId": "task-999-999", "inputResponses": {}}),
        ),
        ("tasks/cancel", json!({"taskId": "task-999-999"})),
    ] {
        let mut params = params;
        params["_meta"] = meta(tasks_caps());
        let frame = session.rpc(method, params);
        assert_eq!(frame["error"]["code"], -32602, "{method}: {frame}");
        assert_eq!(
            frame["error"]["message"], "unknown task: task-999-999",
            "{method}: {frame}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}
