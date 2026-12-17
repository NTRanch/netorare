//! The MCP Events surface's protocol proof (SEP-3415,
//! poll mode).
//!
//! A scripted client drives the real binary over stdio
//! against a fixture jobs root (the gate-stack battery's
//! clean path, as in `tasks_wire.rs`):
//!
//! - a client declaring `io.modelcontextprotocol/events`
//!   sees the extension advertised on discover, reads
//!   the five task-lifecycle classes from `events/list`,
//!   and polls them from `events/poll` over the durable
//!   log the task store appends to — created and
//!   completed for a real run, the completed event
//!   carrying the same `job_id` the run record carries;
//! - the first poll baselines at the head (no events, a
//!   fresh cursor), and a cursor resumes without repeats;
//! - a mid-run cancel emits the auxiliary
//!   `cancel_requested` event and *not* `cancelled`
//!   (the run's outcome stands), and a post-allocation
//!   refusal emits `failed` with `reason: "refusal"`;
//! - refusal shapes: a foreign cursor is refused
//!   `NR-NO-SUCH-EVENT` and the push modes are refused
//!   `-32601`;
//! - a client that did not declare the extension is
//!   still served `events/list` / `events/poll`
//!   (SEP-3415: client declaration is a MAY, and the
//!   `-32601` fallback is only for servers that do not
//!   offer the extension — the declaration gate was
//!   the defect cured 2026-12-16).
//!
//! The deadline-failure event and the retention bound
//! are proven at the store level (the task store's and
//! the event log's unit batteries): the working
//! deadline's floor is two hours and retention is 512,
//! neither of which a wire battery can wait out.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(60);
const POLL_TIMEOUT: Duration = Duration::from_secs(180);

// ---------- fixture state ----------

fn fixture_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("netorare-events-{tag}-{}", std::process::id()));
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
        netorare::dataset::create_manifest(&data_dir, &json!({"source": "events-wire"})).unwrap();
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
        "name": format!("events-wire-{tag}"),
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

/// Both extensions declared: the full rider surface.
fn full_caps() -> Value {
    json!({"extensions": {
        "io.modelcontextprotocol/tasks": {},
        "io.modelcontextprotocol/events": {},
    }})
}

/// Tasks only: the Events extension withheld.
fn tasks_only_caps() -> Value {
    json!({"extensions": {"io.modelcontextprotocol/tasks": {}}})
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

    fn task_call(&mut self, name: &str, arguments: Value) -> Value {
        self.rpc(
            "tools/call",
            json!({"name": name, "arguments": arguments, "_meta": meta(full_caps())}),
        )
    }

    fn get_task(&mut self, task_id: &str) -> Value {
        self.rpc(
            "tasks/get",
            json!({"taskId": task_id, "_meta": meta(full_caps())}),
        )
    }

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

    fn events(&mut self, method: &str, params: Value, caps: &Value) -> Value {
        let mut params = params;
        params["_meta"] = meta(caps.clone());
        self.rpc(method, params)
    }

    /// Poll one class from a cursor; returns the result object.
    fn poll_events(&mut self, name: &str, cursor: Option<&str>) -> Value {
        let frame = self.events(
            "events/poll",
            json!({"name": name, "cursor": cursor}),
            &full_caps(),
        );
        assert!(frame.get("result").is_some(), "poll failed: {frame}");
        frame["result"].clone()
    }
}

/// Run one task to completion; returns (task id, run record).
fn run_task(session: &mut Session, spec: &Value) -> (String, Value) {
    let frame = session.task_call("finetune_run", json!({"spec": spec}));
    assert_eq!(frame["result"]["resultType"], "task", "{frame}");
    let task_id = frame["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_string();
    let terminal = session.poll_until_terminal(&task_id);
    assert_eq!(terminal["result"]["status"], "completed", "{terminal}");
    let result = &terminal["result"]["result"];
    let text = result["content"][0]["text"].as_str().expect("text content");
    let record: Value = serde_json::from_str(text).expect("record parses");
    (task_id, record)
}

// ---------- validation half ----------

#[test]
fn discover_advertises_the_events_extension_poll_mode() {
    let (root, _spec) = build_fixture("discover", false);
    let mut session = spawn_server(&root);
    let result = session.discover(full_caps());
    let extensions = &result["capabilities"]["extensions"];
    assert!(
        extensions["io.modelcontextprotocol/events"].is_object(),
        "discover must advertise the events extension: {result}"
    );
    assert_eq!(
        extensions["io.modelcontextprotocol/events"]["delivery"],
        json!(["poll"]),
        "the advertisement names poll mode: {result}"
    );
    // The sibling advertisements are kept.
    assert!(extensions["io.modelcontextprotocol/tasks"].is_object());
    assert!(extensions["io.modelcontextprotocol/ui"].is_object());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn events_list_names_the_five_task_classes() {
    let (root, _spec) = build_fixture("list", false);
    let mut session = spawn_server(&root);
    session.discover(full_caps());
    let frame = session.events("events/list", json!({}), &full_caps());
    let result = &frame["result"];
    assert_eq!(result["resultType"], "complete", "{frame}");
    let names: Vec<&str> = result["events"]
        .as_array()
        .expect("event descriptors")
        .iter()
        .map(|d| d["name"].as_str().expect("a name"))
        .collect();
    assert_eq!(
        names,
        [
            "tasks.task.created",
            "tasks.task.completed",
            "tasks.task.failed",
            "tasks.task.cancelled",
            "tasks.task.cancel_requested",
        ]
    );
    for d in result["events"].as_array().unwrap() {
        assert_eq!(d["delivery"], json!(["poll"]), "{d}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn task_lifecycle_emits_created_and_completed_with_the_job_id() {
    let (root, spec) = build_fixture("lifecycle", false);
    let mut session = spawn_server(&root);
    session.discover(full_caps());

    // First poll baselines at the head of the empty log.
    let baseline = session.poll_events("tasks.task.created", None);
    assert_eq!(baseline["cursor"], "ntev1:0", "{baseline}");
    assert_eq!(baseline["events"].as_array().unwrap().len(), 0);

    let (task_id, record) = run_task(&mut session, &spec);
    let job_id = record["job_id"].as_str().expect("job id");

    let created = session.poll_events("tasks.task.created", Some("ntev1:0"));
    let events = created["events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "{created}");
    assert_eq!(events[0]["name"], "tasks.task.created");
    assert_eq!(events[0]["data"]["taskId"], task_id);
    assert_eq!(events[0]["data"]["tool"], "finetune_run");
    assert!(events[0]["eventId"].as_str().unwrap().starts_with("ntev-"));
    assert_eq!(created["cursor"], "ntev1:2", "{created}");

    let completed = session.poll_events("tasks.task.completed", Some("ntev1:0"));
    let events = completed["events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "{completed}");
    assert_eq!(events[0]["data"]["taskId"], task_id);
    assert_eq!(events[0]["data"]["jobId"], job_id);

    // Resuming from the head cursor: nothing repeats.
    let resumed = session.poll_events("tasks.task.created", Some("ntev1:2"));
    assert_eq!(resumed["events"].as_array().unwrap().len(), 0);
    assert_eq!(resumed["hasMore"], false);

    // The durable log is on disk, beside the job records.
    let log_text = std::fs::read_to_string(root.join("events").join("log.jsonl")).unwrap();
    assert_eq!(log_text.lines().count(), 2, "{log_text}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn first_poll_after_activity_baselines_at_the_head() {
    let (root, spec) = build_fixture("baseline", false);
    let mut session = spawn_server(&root);
    session.discover(full_caps());
    let _ = run_task(&mut session, &spec);
    // No cursor: the poll returns the head cursor and no
    // events — history is not replayed to a new poller.
    let baseline = session.poll_events("tasks.task.created", None);
    assert_eq!(baseline["cursor"], "ntev1:2", "{baseline}");
    assert_eq!(baseline["events"].as_array().unwrap().len(), 0);
    let _ = std::fs::remove_dir_all(&root);
}

// ---------- adversarial half ----------

#[test]
fn cancel_mid_run_emits_cancel_requested_not_cancelled() {
    let (root, spec) = build_fixture("cancel", true);
    let mut session = spawn_server(&root);
    session.discover(full_caps());

    let frame = session.task_call("finetune_run", json!({"spec": spec}));
    let task_id = frame["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_string();
    // Wait until the engine is provably inside the run.
    let jobs_dir = root.join("jobs");
    let deadline = Instant::now() + TIMEOUT;
    while !jobs_dir.exists() || std::fs::read_dir(&jobs_dir).unwrap().next().is_none() {
        assert!(Instant::now() < deadline, "job never allocated");
        std::thread::sleep(Duration::from_millis(100));
    }
    let frame = session.rpc(
        "tasks/cancel",
        json!({"taskId": task_id, "_meta": meta(full_caps())}),
    );
    assert!(frame.get("result").is_some(), "cancel failed: {frame}");
    // Cooperatively, the running engine's outcome stands.
    let terminal = session.poll_until_terminal(&task_id);
    assert_eq!(terminal["result"]["status"], "completed", "{terminal}");

    let aux = session.poll_events("tasks.task.cancel_requested", Some("ntev1:0"));
    let events = aux["events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "{aux}");
    assert_eq!(events[0]["data"]["taskId"], task_id);

    let cancelled = session.poll_events("tasks.task.cancelled", Some("ntev1:0"));
    assert_eq!(
        cancelled["events"].as_array().unwrap().len(),
        0,
        "a mid-run cancel must not fabricate a cancelled event: {cancelled}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn post_allocation_refusal_emits_failed_with_reason_refusal() {
    let (root, mut spec) = build_fixture("refusal", false);
    spec.as_object_mut().unwrap().remove("dataset_manifest");
    let mut session = spawn_server(&root);
    session.discover(full_caps());

    let frame = session.task_call("finetune_run", json!({"spec": spec}));
    let task_id = frame["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_string();
    let terminal = session.poll_until_terminal(&task_id);
    assert_eq!(terminal["result"]["status"], "failed", "{terminal}");

    let failed = session.poll_events("tasks.task.failed", Some("ntev1:0"));
    let events = failed["events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "{failed}");
    assert_eq!(events[0]["data"]["taskId"], task_id);
    assert_eq!(events[0]["data"]["reason"], "refusal");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn foreign_cursor_and_push_modes_refuse_undeclared_clients_serve() {
    let (root, _spec) = build_fixture("refusals", false);
    let mut session = spawn_server(&root);
    session.discover(full_caps());

    // A cursor from the twin's namespace: NR-NO-SUCH-EVENT.
    let frame = session.events(
        "events/poll",
        json!({"name": "tasks.task.created", "cursor": "bsev1:0"}),
        &full_caps(),
    );
    assert_eq!(frame["error"]["code"], -32023, "{frame}");
    assert!(
        frame["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("NR-NO-SUCH-EVENT"),
        "{frame}"
    );

    // An unknown event class: NotFound.
    let frame = session.events(
        "events/poll",
        json!({"name": "tasks.task.progress", "cursor": null}),
        &full_caps(),
    );
    assert_eq!(frame["error"]["code"], -32023, "{frame}");

    // Push modes: method-not-found.
    for method in ["events/subscribe", "events/stream"] {
        let frame = session.events(method, json!({}), &full_caps());
        assert_eq!(frame["error"]["code"], -32601, "{method}: {frame}");
    }

    // A client that withheld the extension is still
    // served: SEP-3415 makes client declaration a MAY,
    // and `-32601` is the fallback only for a server
    // that does not offer the extension. (Before the
    // 2026-12-16 cure this server gated on declaration
    // and answered these frames `-32601` despite
    // advertising events — the defect of record.)
    for caps in [tasks_only_caps(), json!({})] {
        let frame = session.events(
            "events/poll",
            json!({"name": "tasks.task.created", "cursor": null}),
            &caps,
        );
        assert!(frame.get("result").is_some(), "undeclared poll: {frame}");
        let frame = session.events("events/list", json!({}), &caps);
        assert!(frame.get("result").is_some(), "undeclared list: {frame}");
        assert_eq!(
            frame["result"]["events"].as_array().unwrap().len(),
            5,
            "undeclared list: {frame}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}
