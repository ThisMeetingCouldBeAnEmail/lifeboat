//! The application layer between the backup engine and its two front ends (the window and
//! the command line). Nothing in here knows about a UI.
//!
//! Data flows one way:
//!
//! ```text
//!   files on disk ──▶ snapshot::Watcher ──▶ Arc<Snapshot> ──▶ front end
//!        ▲                                                      │
//!        │      edit::Edit      (change jobs, places, settings) │
//!        ├───── request::Request (short questions and changes) ◀┤
//!        └───── launch::Task    (backups, checks, restores)   ◀─┘
//! ```
//!
//! - A [`snapshot::Snapshot`] is immutable and complete: views never touch the disk.
//! - An [`edit::Edit`] re-reads the configuration, changes it and writes it back.
//! - A [`request::Request`] is answered in this process for the user's jobs and by
//!   `pkexec lifeboat --system request` for administrator jobs, with the same types.
//! - A [`launch::Task`] is a separate process that outlives whoever started it.

pub mod edit;
pub mod launch;
pub mod recovery;
pub mod request;
pub mod snapshot;
pub mod system;
pub mod timeline;

/// True when the LIFEBOAT_*_DIR overrides point at a demo or test setup. Nothing outside
/// those folders may be changed then: no systemd units, no notifications.
pub fn sandboxed() -> bool {
    std::env::var_os("LIFEBOAT_CONFIG_DIR").is_some()
}
