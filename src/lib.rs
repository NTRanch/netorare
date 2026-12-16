//! netorare — library root.
//!
//! The server type lives in [`server`], the tool
//! implementations in [`tools`], the read-only artefact
//! census in [`census`], and the stdio era guard in
//! [`guard`]. The tracks build adds: [`ingest`] (the
//! ingest gate), [`dataset`] (dataset manifests),
//! [`device`] (GPU discipline), [`jobs`] (the job
//! engine, adapters, gates, and the artefact registry),
//! [`abliteration`] (the abliteration track), and
//! [`exec`] (bounded subprocess execution). The Tasks
//! surface (SEP-2663) lives in [`tasks`]: the three run
//! tools as durable task handles over the same jobs.
//! The Events surface (SEP-3415, poll mode) lives in
//! [`events`]: the task lifecycle as a durable,
//! cursor-resumable event stream, generated at the
//! task store's choke points.

pub mod abliteration;
pub mod app;
pub mod census;
pub mod config;
pub mod dataset;
pub mod device;
pub mod events;
pub mod exec;
pub mod guard;
pub mod ingest;
pub mod jobs;
pub mod server;
pub mod tasks;
pub mod tools;
pub mod tui;

/// Seconds since the Unix epoch, for record timestamps.
/// A system-clock failure yields 0 rather than a panic:
/// timestamps annotate records, they never gate them.
pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
