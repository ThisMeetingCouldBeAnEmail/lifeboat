//! Lifeboat backup engine.
//!
//! - [`model`]: jobs, destinations, settings
//! - [`repo`]: on-disk repository format (Lifeboat 3 compatible format 1, and format 2
//!   with zstd compression and XChaCha20-Poly1305 encryption)
//! - [`ops`]: backup (full / incremental), integrity check, retention, restore
//! - [`retention`]: which restore points to keep; [`history`]: versions of a file across points
//! - [`conditions`]: reasons a scheduled run should wait
//! - [`runner`]: a job run as a session with progress, log and state
//! - [`schedule`] and [`health`]: when jobs run and how healthy they are

pub mod dest;
pub mod errors;
pub mod conditions;
pub mod health;
pub mod history;
pub mod legacy;
pub mod manifest;
pub mod metrics;
pub mod model;
pub mod ops;
pub mod repo;
pub mod retention;
pub mod runner;
pub mod schedule;
pub mod store;
pub mod sys;
pub mod util;

pub use model::*;

/// The version, from Cargo.toml.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Set by the SIGTERM/SIGINT handler of a running job: stop as soon as possible.
pub static SIGNALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Error used when a run was stopped.
#[derive(Debug, Clone, Copy)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stopped by user")
    }
}
impl std::error::Error for Cancelled {}

/// True when a run ended because someone stopped it.
pub fn is_cancelled(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.is::<Cancelled>()
            || c.downcast_ref::<std::io::Error>().and_then(|io| io.get_ref()).map(|i| i.is::<Cancelled>()).unwrap_or(false)
    })
}
