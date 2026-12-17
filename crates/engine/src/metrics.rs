//! Lifeboat's numbers in the Prometheus text format, for `lifeboat metrics`.
//!
//! Every series carries `backup` (the job's name), `id` and `scope`. The label is not
//! called `job` on purpose: Prometheus sets `job` itself, to the name of the scrape job,
//! and would rename ours to `exported_job`.
//!
//! Timestamps are seconds since 1970, so `time() - lifeboat_job_last_success_timestamp_seconds`
//! is the age of the last good backup. A series that would have no value (a job that never
//! ran has no last run) is left out instead of being written as 0, which would read as 1970.

use crate::health::{self, HealthLevel};
use crate::model::*;
use crate::store::{JobState, Session};
use chrono::{DateTime, Local};
use std::fmt::Write;

/// What one job looks like from the outside right now.
pub struct JobFacts {
    pub job: Job,
    pub state: JobState,
    pub settings: Settings,
    /// The session behind `state.last_session`, when it can still be read.
    pub last: Option<Session>,
    pub running: bool,
}

/// Each metric is written once with its HELP and TYPE lines, then one row per job.
struct Out {
    text: String,
}

impl Out {
    /// Writes one metric with its HELP and TYPE lines. Metrics without rows are left out.
    fn metric(&mut self, name: &str, help: &str, rows: impl IntoIterator<Item = (String, f64)>) {
        let rows: Vec<_> = rows.into_iter().collect();
        if rows.is_empty() {
            return;
        }
        let _ = writeln!(self.text, "# HELP {name} {help}\n# TYPE {name} gauge");
        for (labels, v) in rows {
            let _ = writeln!(self.text, "{name}{{{labels}}} {v}");
        }
    }
}

/// Escapes a label value: backslash, quote and newline.
fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " ")
}

/// The labels every job metric carries.
fn labels(j: &Job) -> String {
    let scope = if j.scope == Scope::System { "admin" } else { "user" };
    format!("backup=\"{}\",id=\"{}\",scope=\"{scope}\"", esc(&j.name), esc(&j.id))
}

/// A time as Unix seconds, the way Prometheus wants timestamps.
fn secs(t: Option<DateTime<Local>>) -> Option<f64> {
    t.map(|t| t.timestamp_millis() as f64 / 1000.0)
}

/// The result of a run as one number, so it can be graphed and alerted on.
pub fn result_code(status: &str) -> Option<f64> {
    match status {
        "Success" => Some(0.0),
        "Warning" => Some(1.0),
        "Failed" => Some(2.0),
        "Stopped" => Some(3.0),
        _ => None, // running, or never ran
    }
}

/// The whole page Prometheus reads.
pub fn render(jobs: &[JobFacts], places: &[Destination], now: DateTime<Local>) -> String {
    let mut o = Out { text: String::new() };
    let os = if cfg!(windows) { "windows" } else { "linux" };
    o.metric("lifeboat_build_info", "Lifeboat version and operating system; always 1", [(format!("version=\"{}\",os=\"{os}\"", crate::VERSION), 1.0)]);

    // one evaluation per job, shared by the metrics below
    let healths: Vec<_> = jobs.iter().map(|f| health::evaluate_with(&f.job, &f.state, &f.settings, now)).collect();
    let each = |f: &dyn Fn(&JobFacts, &health::JobHealth) -> Option<f64>| -> Vec<(String, f64)> {
        jobs.iter().zip(&healths).filter_map(|(j, h)| f(j, h).map(|v| (labels(&j.job), v))).collect()
    };

    o.metric("lifeboat_job_info", "One row per job, with the place it backs up to; always 1", {
        jobs.iter().map(|f| {
            let place = places.iter().find(|p| p.id == f.job.destination).map(|p| p.name.as_str()).unwrap_or("");
            (format!("{},place=\"{}\"", labels(&f.job), esc(place)), 1.0)
        })
    });
    o.metric(
        "lifeboat_job_health",
        "0 protected, 1 not protected yet (new or switched off), 2 needs attention, 3 at risk",
        each(&|_, h| {
            Some(match h.level {
                HealthLevel::Ok => 0.0,
                HealthLevel::Unknown => 1.0,
                HealthLevel::Warning => 2.0,
                HealthLevel::Critical => 3.0,
            })
        }),
    );
    o.metric("lifeboat_job_issues", "How many problems Lifeboat sees with the job (lifeboat check lists them)", each(&|_, h| Some(h.issues.len() as f64)));
    o.metric("lifeboat_job_enabled", "1 when the job runs on its schedule, 0 when it is switched off", each(&|f, _| Some(f.job.enabled as u8 as f64)));
    o.metric("lifeboat_job_running", "1 while a backup, check, restore or copy of the job runs", each(&|f, _| Some(f.running as u8 as f64)));
    o.metric("lifeboat_job_last_success_timestamp_seconds", "When the last backup that made a restore point finished", each(&|f, _| secs(f.state.last_success)));
    o.metric("lifeboat_job_last_run_timestamp_seconds", "When the last backup ended (or started, while it runs)", each(&|f, _| secs(f.state.last_end.or(f.state.last_run))));
    o.metric("lifeboat_job_last_run_result", "Result of the last backup: 0 success, 1 warnings, 2 failed, 3 stopped", each(&|f, _| result_code(&f.state.last_status)));
    o.metric("lifeboat_job_next_run_timestamp_seconds", "When the scheduler starts the job next", each(&|_, h| secs(h.next_run)));

    // details of the last run, from its session file
    fn last(f: &JobFacts) -> Option<&Session> {
        f.last.as_ref().filter(|s| s.kind == "backup")
    }
    o.metric(
        "lifeboat_job_last_run_duration_seconds",
        "How long the last backup took",
        each(&|f, _| last(f).and_then(|s| Some((s.end? - s.start?).num_milliseconds() as f64 / 1000.0))),
    );
    o.metric("lifeboat_job_last_run_files", "Files in the last backup", each(&|f, _| last(f).map(|s| s.stats.files as f64)));
    o.metric("lifeboat_job_last_run_bytes", "Size of everything in the last backup, in bytes", each(&|f, _| last(f).map(|s| s.stats.total_bytes as f64)));
    o.metric("lifeboat_job_last_run_written_bytes", "Bytes the last backup wrote to the place, after compression", each(&|f, _| last(f).map(|s| s.stats.bytes_written as f64)));
    o.metric("lifeboat_job_last_run_skipped_files", "Files the last backup could not read", each(&|f, _| last(f).map(|s| s.stats.skipped as f64)));

    o.metric("lifeboat_job_restore_points", "Restore points the job has", each(&|f, _| Some(f.state.points.len() as f64)));
    o.metric("lifeboat_job_repository_bytes", "Space the job's backups take on the place", each(&|f, _| Some(f.state.repo_bytes as f64)));
    o.metric("lifeboat_place_size_bytes", "Size of the disk the job backs up to, as last seen", each(&|f, _| (f.state.dest_total > 0).then_some(f.state.dest_total as f64)));
    o.metric("lifeboat_place_free_bytes", "Free space on the disk the job backs up to, as last seen", each(&|f, _| (f.state.dest_total > 0).then_some(f.state.dest_free as f64)));
    o.metric("lifeboat_job_last_check_timestamp_seconds", "When the job's backups were last checked", each(&|f, _| secs(f.state.last_verify)));
    o.metric(
        "lifeboat_job_last_check_ok",
        "1 the last check found all data, 0 it found damage",
        each(&|f, _| (!f.state.last_verify_result.is_empty()).then(|| (f.state.last_verify_result == "ok") as u8 as f64)),
    );
    o.metric("lifeboat_job_last_rehearsal_timestamp_seconds", "When files were last restored as a test", each(&|f, _| secs(f.state.last_rehearsal)));
    o.metric(
        "lifeboat_job_rehearsal_ok",
        "1 the last restore rehearsal got every file back, 0 it did not",
        each(&|f, _| (!f.state.last_rehearsal_result.is_empty()).then(|| (f.state.last_rehearsal_result == "ok") as u8 as f64)),
    );
    o.metric("lifeboat_job_second_copy_timestamp_seconds", "Last complete copy to the job's second place", each(&|f, _| secs(f.state.last_copy)));

    let paused = jobs.iter().any(|f| f.settings.paused(now).is_some());
    o.metric("lifeboat_scheduler_paused", "1 while scheduled backups are paused", [(String::new(), paused as u8 as f64)]);
    o.text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_has_labels_and_leaves_out_unknown_values() {
        let job = Job { id: "a1".into(), name: "My \"docs\"".into(), destination: "p".into(), enabled: true, ..Default::default() };
        let place = Destination { id: "p".into(), name: "NAS".into(), ..Default::default() };
        let state = JobState { last_status: "Warning".into(), repo_bytes: 42, ..Default::default() };
        let facts = [JobFacts { job, state, settings: Settings::default(), last: None, running: false }];
        let t = render(&facts, &[place], Local::now());
        assert!(t.contains("lifeboat_job_info{backup=\"My \\\"docs\\\"\",id=\"a1\",scope=\"user\",place=\"NAS\"} 1"), "{t}");
        assert!(t.contains("lifeboat_job_last_run_result{backup=\"My \\\"docs\\\"\",id=\"a1\",scope=\"user\"} 1"), "{t}");
        assert!(t.contains("lifeboat_job_repository_bytes{backup=\"My \\\"docs\\\"\",id=\"a1\",scope=\"user\"} 42"), "{t}");
        // never succeeded: no timestamp at all, rather than one from 1970
        assert!(!t.contains("lifeboat_job_last_success_timestamp_seconds{"), "{t}");
        assert!(t.contains("lifeboat_scheduler_paused{} 0"), "{t}");
    }
}
