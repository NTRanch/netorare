//! netorare — the NTRanch NSFW fleet's
//! model-alignment MCP server.
//!
//! Born on the fleet's standardized pattern (D-113):
//! rmcp, the modern protocol era only (2026-07-28).
//! Sessions open with `server/discover`; there is no
//! `initialize` handshake. Legacy contact is refused at
//! the stdio front door (see `guard`) with the typed
//! `-32022` unsupported-version error, naming 2026-07-28
//! as the one supported version.
//!
//! Usage: `netorare [--config <path>]` (serve stdio) · `netorare --tui`
//! (the terminal front desk) · `netorare --run-job
//! <spec.json>` (run one track job by hand — the same
//! engine the MCP run tools drive) · `netorare
//! --events` / `netorare --events-poll <event-name>
//! [--cursor C] [--max-events N] [--max-age-ms N]` (the
//! Events surface by hand — the same log the MCP
//! `events/list` / `events/poll` serve) · `netorare
//! --version`

#![forbid(unsafe_code)]

use std::process::ExitCode;
use std::sync::Arc;

use rmcp::ServiceExt;
use rmcp::transport::async_rw::AsyncRwTransport;
use tokio::sync::Mutex;

use netorare::guard;
use netorare::server;

/// Duplex buffer between the era guard and the SDK
/// service. Request lines can reach the 4 MiB line
/// bound; the SDK consumes incrementally, so this only
/// needs to cover response bursts.
const DUPLEX_BUFFER_BYTES: usize = 1024 * 1024;

/// Wire the pieces together: the guard owns stdio, the
/// SDK service sits behind an in-process duplex, and a
/// pump copies its responses back to stdout through the
/// same lock the guard writes with.
async fn run() -> std::io::Result<()> {
    let (client_side, server_side) = tokio::io::duplex(DUPLEX_BUFFER_BYTES);
    let (server_read, server_write) = tokio::io::split(server_side);
    let (client_read, client_write) = tokio::io::split(client_side);
    let stdout: guard::SharedStdout = Arc::new(Mutex::new(tokio::io::stdout()));

    let ordering = guard::Ordering::new();
    let handler = server::NetorareServer::new();
    let serve = tokio::spawn(async move {
        let transport = AsyncRwTransport::new_server(server_read, server_write);
        match handler.serve(transport).await {
            Ok(running) => running
                .waiting()
                .await
                .map(|_| ())
                .map_err(|e| std::io::Error::other(e.to_string())),
            // The client closed the connection before
            // selecting a lifecycle (a probe, a spawn
            // check, a client that only ever wanted the
            // refusal): bare EOF is a clean end of
            // session.
            Err(rmcp::service::ServerInitializeError::ConnectionClosed(_)) => Ok(()),
            Err(e) => Err(std::io::Error::other(e.to_string())),
        }
    });
    let mut pump = tokio::spawn(guard::pump(
        client_read,
        Arc::clone(&stdout),
        Arc::clone(&ordering),
    ));

    // When stdin reaches EOF the guard shuts the duplex
    // write side down, which ends the SDK service; the
    // pump ends when the service's transport drops. The
    // pump wait is bounded as a backstop.
    let guard_result = guard::run(tokio::io::stdin(), client_write, stdout, ordering).await;
    let serve_result = match serve.await {
        Ok(result) => result,
        Err(e) => Err(std::io::Error::other(e.to_string())),
    };
    if tokio::time::timeout(std::time::Duration::from_secs(2), &mut pump)
        .await
        .is_err()
    {
        pump.abort();
    }
    guard_result.and(serve_result)
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // The XDG config file (see netorare::config): `--config
    // <path>` names it explicitly; a present-but-malformed
    // file is a startup error on every verb, never a silent
    // half-read.
    let mut index = 0;
    while index < args.len() {
        if args[index] == "--config" {
            let Some(path) = args.get(index + 1) else {
                eprintln!("netorare: --config requires a value");
                return ExitCode::from(2);
            };
            netorare::config::set_config_path(std::path::PathBuf::from(path));
            args.drain(index..=index + 1);
        } else if let Some(value) = args[index].strip_prefix("--config=") {
            netorare::config::set_config_path(std::path::PathBuf::from(value.to_string()));
            args.remove(index);
        } else {
            index += 1;
        }
    }
    if let Err(error) = netorare::config::load() {
        eprintln!("netorare: {error}");
        return ExitCode::FAILURE;
    }
    match args.first().map(String::as_str) {
        Some("--version") => {
            println!("netorare {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Some("--run-job") => {
            let Some(spec_path) = args.get(1) else {
                eprintln!("netorare: --run-job needs a spec path");
                return ExitCode::from(2);
            };
            let spec = match netorare::jobs::read_json(std::path::Path::new(spec_path)) {
                Ok(spec) => spec,
                Err(e) => {
                    eprintln!("netorare: cannot read job spec: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let record = match spec["track"].as_str() {
                Some("abliteration") => netorare::abliteration::run_abliteration_job(&spec),
                Some("finetune") | Some("lora") => netorare::jobs::run_finetune_job(&spec),
                other => {
                    eprintln!(
                        "netorare: spec track must be finetune, lora, or abliteration (got {other:?})"
                    );
                    return ExitCode::from(2);
                }
            };
            return match record {
                Ok(record) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&record)
                            .unwrap_or_else(|_| record.to_string())
                    );
                    if record["status"].as_str() == Some("registered") {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::FAILURE
                    }
                }
                Err(e) => {
                    eprintln!("netorare: job spec refused: {e}");
                    ExitCode::FAILURE
                }
            };
        }
        Some("--events") => {
            let log = netorare::events::EventLog::open_default();
            return match netorare::events::list_cli(&log) {
                Ok(payload) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&payload)
                            .unwrap_or_else(|_| payload.to_string())
                    );
                    ExitCode::SUCCESS
                }
                Err(failure) => {
                    eprintln!("netorare: events: {}: {}", failure.code, failure.message);
                    ExitCode::FAILURE
                }
            };
        }
        Some("--events-poll") => {
            let Some(name) = args.get(1) else {
                eprintln!("netorare: --events-poll needs an event name (see: netorare --events)");
                return ExitCode::from(2);
            };
            let mut params = serde_json::json!({"name": name});
            let mut rest = args.iter().skip(2);
            while let Some(flag) = rest.next() {
                let (key, numeric) = match flag.as_str() {
                    "--cursor" => ("cursor", false),
                    "--max-events" => ("maxEvents", true),
                    "--max-age-ms" => ("maxAgeMs", true),
                    other => {
                        eprintln!("netorare: unknown --events-poll flag: {other}");
                        return ExitCode::from(2);
                    }
                };
                let Some(raw) = rest.next() else {
                    eprintln!("netorare: --events-poll flag {flag} needs a value");
                    return ExitCode::from(2);
                };
                if numeric {
                    match raw.parse::<u64>() {
                        Ok(n) => params[key] = serde_json::json!(n),
                        Err(_) => {
                            eprintln!("netorare: --events-poll flag {flag} needs a number");
                            return ExitCode::from(2);
                        }
                    }
                } else {
                    params[key] = serde_json::Value::String(raw.clone());
                }
            }
            let log = netorare::events::EventLog::open_default();
            return match netorare::events::poll_cli(&log, &params) {
                Ok(payload) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&payload)
                            .unwrap_or_else(|_| payload.to_string())
                    );
                    ExitCode::SUCCESS
                }
                Err(failure) => {
                    eprintln!(
                        "netorare: events-poll: {}: {}",
                        failure.code, failure.message
                    );
                    ExitCode::FAILURE
                }
            };
        }
        Some("--tui") => {
            return match netorare::tui::run() {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("netorare: tui ended: {e}");
                    ExitCode::FAILURE
                }
            };
        }
        Some(other) => {
            eprintln!("netorare: unknown argument: {other}");
            return ExitCode::from(2);
        }
        None => {}
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("netorare: cannot start runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("netorare: serve loop ended: {e}");
            ExitCode::FAILURE
        }
    }
}
