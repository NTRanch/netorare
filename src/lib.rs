//! netorare — library root.
//!
//! The server type lives in [`server`], the tool
//! implementations in [`tools`], the read-only artefact
//! census in [`census`], and the stdio era guard in
//! [`guard`].

pub mod census;
pub mod guard;
pub mod server;
pub mod tools;
pub mod tui;
