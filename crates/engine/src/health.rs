//! Backup health: the checks behind the dashboard, `lifeboat check` and notifications.

use crate::model::*;
use crate::schedule;
use crate::store::*;
use chrono::{DateTime, Duration, Local};
use serde::Serialize;

/// How worried to be about a job, in order: the worst one wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HealthLevel {
    Ok,
    /// Never ran, disabled, or nothing to judge yet.
    Unknown,
    Warning,
    Critical,
}

impl HealthLevel {
    /// The word the window shows.
    pub fn label(self) -> &'static str {
        match self {
            HealthLevel::Ok => "Protected",
            HealthLevel::Unknown => "Not protected yet",
            HealthLevel::Warning => "Needs attention",
            HealthLevel::Critical => "At risk",
        }
    }
}

/// One thing wrong with a job, said in a sentence.
#[derive(Clone, Debug, Serialize)]
pub struct Issue {
    pub level: HealthLevel,
    pub text: String,
}

/// A job's health and the reasons for it.
#[derive(Clone, Debug, Serialize)]
pub struct JobHealth {
    pub job_id: String,
    pub job_name: String,
    pub level: HealthLevel,
    pub issues: Vec<Issue>,
    pub next_run: Option<DateTime<Local>>,
    pub last_success: Option<DateTime<Local>>,
    pub points: usize,
}

/// Days without a finished copy before the second place counts as neglected.
const COPY_STALE_DAYS: i64 = 14;

/// [`evaluate`], but runs missed on purpose (a pause) are not a problem. A pause that
/// lasts too long still shows up as an old last backup.
pub fn evaluate_with(job: &Job, st: &JobState, settings: &Settings, now: DateTime<Local>) -> JobHealth {
    let mut h = evaluate(job, st, now);
    if settings.paused(now).is_some() {
        h.issues.retain(|i| !i.text.starts_with(MISSED));
        h.level = h.issues.iter().map(|i| i.level).max().unwrap_or(HealthLevel::Ok);
    }
    h
}

// Missed runs are found by this prefix, so they can be dropped once a run has started.
const MISSED: &str = "Missed the scheduled backup";

/// Decides how a job is doing. The rule is simple: a job is protected when it has a
/// recent good backup that was checked; everything else gets a sentence saying what
/// is missing, from "not run yet" to "the backups are damaged".
pub fn evaluate(job: &Job, st: &JobState, now: DateTime<Local>) -> JobHealth {
    let mut issues: Vec<Issue> = Vec::new();
    let mut add = |level, text: String| issues.push(Issue { level, text });
    let running = st.last_status == ST_RUNNING;

    if !job.enabled {
        add(HealthLevel::Unknown, "Job is disabled: no scheduled backups".into());
    }
    match st.last_status.as_str() {
        ST_FAILED => add(
            HealthLevel::Critical,
            format!("Last backup failed{}", if st.last_message.is_empty() { String::new() } else { format!(": {}", st.last_message) }),
        ),
        ST_WARNING => add(HealthLevel::Warning, "Last backup finished with warnings".into()),
        ST_STOPPED => add(HealthLevel::Warning, "Last backup was stopped before it finished".into()),
        _ => {}
    }
    if st.last_success.is_none() && st.points.is_empty() && !running {
        add(HealthLevel::Unknown, "No restore point yet".into());
    }
    if job.enabled && !running {
        if let Some(slot) = schedule::missed_since(job, st, now) {
            add(HealthLevel::Warning, format!("{MISSED} of {}", slot.format("%a %d %b %H:%M")));
        }
    }
    if let (Some(iv), Some(ok)) = (schedule::expected_interval(&job.schedule), st.last_success) {
        if job.enabled && now - ok > iv * 2 + Duration::hours(2) {
            add(HealthLevel::Warning, format!("Last successful backup was {}", human_age(ok, now)));
        }
    }
    match st.last_verify_result.as_str() {
        "failed" => add(HealthLevel::Critical, "Integrity check found damaged backup data".into()),
        _ => {}
    }
    if st.points.iter().any(|p| p.verified == "failed") && st.last_verify_result != "failed" {
        add(HealthLevel::Warning, "Some restore points failed their integrity check".into());
    }
    if st.last_rehearsal_result == "failed" {
        add(HealthLevel::Critical, "Restore rehearsal failed: some files could not be brought back".into());
    }
    if !job.copy_to.is_empty() {
        if !st.copy_error.is_empty() {
            add(HealthLevel::Warning, format!("The second copy failed: {}", st.copy_error));
        } else if !st.points.is_empty() && st.last_copy.or(st.points[0].created).is_some_and(|t| now - t > Duration::days(COPY_STALE_DAYS)) {
            add(HealthLevel::Warning, format!("No second copy for {COPY_STALE_DAYS} days"));
        }
    }
    if !st.unusual.is_empty() {
        add(HealthLevel::Warning, format!("Unusual backup: {}", st.unusual));
    }
    if job.health_check_days > 0 && !st.points.is_empty() {
        let due = match st.last_health_check {
            None => st.points.first().and_then(|p| p.created).map(|c| now - c > Duration::days(job.health_check_days as i64)).unwrap_or(false),
            Some(t) => now - t > Duration::days(job.health_check_days as i64),
        };
        if due {
            add(HealthLevel::Warning, format!("Full integrity check overdue (every {} days)", job.health_check_days));
        }
    }
    if st.dest_total > 0 && st.dest_free >= 0 {
        let pct = st.dest_free as f64 / st.dest_total as f64;
        if pct < 0.05 {
            add(HealthLevel::Critical, format!("Destination almost full ({} free)", human_bytes(st.dest_free)));
        } else if pct < 0.10 {
            add(HealthLevel::Warning, format!("Destination low on space ({} free)", human_bytes(st.dest_free)));
        }
    }
    let level = issues.iter().map(|i| i.level).max().unwrap_or(HealthLevel::Ok);
    JobHealth {
        job_id: job.id.clone(),
        job_name: job.name.clone(),
        level,
        issues,
        next_run: schedule::next_run(job, st, now),
        last_success: st.last_success,
        points: st.points.len(),
    }
}

/// Prometheus text exposition of the jobs' health (for a node-exporter textfile collector).
pub fn prometheus(jobs: &[(Job, JobState, Settings)], now: DateTime<Local>) -> String {
    let mut s = String::new();
    s.push_str("# HELP lifeboat_job_health 0 ok, 1 unknown, 2 warning, 3 critical\n# TYPE lifeboat_job_health gauge\n");
    for (j, st, set) in jobs {
        let h = evaluate_with(j, st, set, now);
        s.push_str(&format!("lifeboat_job_health{{job=\"{}\"}} {}\n", esc(&j.name), h.level as i32));
    }
    s.push_str("# TYPE lifeboat_job_last_success_timestamp_seconds gauge\n");
    for (j, st, _) in jobs {
        if let Some(t) = st.last_success {
            s.push_str(&format!("lifeboat_job_last_success_timestamp_seconds{{job=\"{}\"}} {}\n", esc(&j.name), t.timestamp()));
        }
    }
    s.push_str("# TYPE lifeboat_job_restore_points gauge\n");
    for (j, st, _) in jobs {
        s.push_str(&format!("lifeboat_job_restore_points{{job=\"{}\"}} {}\n", esc(&j.name), st.points.len()));
    }
    s.push_str("# TYPE lifeboat_job_repository_bytes gauge\n");
    for (j, st, _) in jobs {
        s.push_str(&format!("lifeboat_job_repository_bytes{{job=\"{}\"}} {}\n", esc(&j.name), st.repo_bytes));
    }
    s.push_str("# HELP lifeboat_job_second_copy_timestamp_seconds Last complete copy to the second place\n# TYPE lifeboat_job_second_copy_timestamp_seconds gauge\n");
    for (j, st, _) in jobs {
        if let Some(t) = st.last_copy {
            s.push_str(&format!("lifeboat_job_second_copy_timestamp_seconds{{job=\"{}\"}} {}\n", esc(&j.name), t.timestamp()));
        }
    }
    s.push_str("# HELP lifeboat_job_rehearsal_ok 1 the last restore rehearsal passed, 0 it failed\n# TYPE lifeboat_job_rehearsal_ok gauge\n");
    for (j, st, _) in jobs.iter().filter(|x| !x.1.last_rehearsal_result.is_empty()) {
        s.push_str(&format!("lifeboat_job_rehearsal_ok{{job=\"{}\"}} {}\n", esc(&j.name), (st.last_rehearsal_result == "ok") as i32));
    }
    s
}

/// Escapes a label value for Prometheus' text format.
fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_run_is_critical() {
        let j = Job { enabled: true, created: Some(Local::now()), ..Default::default() };
        let st = JobState { last_status: ST_FAILED.into(), last_message: "disk gone".into(), ..Default::default() };
        let h = evaluate(&j, &st, Local::now());
        assert_eq!(h.level, HealthLevel::Critical);
        assert!(h.issues.iter().any(|i| i.text.contains("disk gone")));
    }

    #[test]
    fn healthy_job() {
        let now = Local::now();
        let j = Job { enabled: true, created: Some(now - Duration::days(3)), health_check_days: 0, ..Default::default() };
        let st = JobState {
            last_status: ST_SUCCESS.into(),
            last_success: Some(now - Duration::hours(1)),
            last_attempt: Some(now - Duration::hours(1)),
            last_run: Some(now - Duration::hours(1)),
            points: vec![PointSummary { id: "x".into(), created: Some(now), ..Default::default() }],
            ..Default::default()
        };
        // a daily 20:00 schedule may have a pending slot depending on the clock; use manual
        let j = Job { schedule: Schedule { mode: ScheduleMode::Manual, ..Default::default() }, ..j };
        assert_eq!(evaluate(&j, &st, now).level, HealthLevel::Ok);
    }

    #[test]
    fn damaged_data_is_critical() {
        let now = Local::now();
        let j = Job { schedule: Schedule { mode: ScheduleMode::Manual, ..Default::default() }, health_check_days: 0, ..Default::default() };
        let st = JobState {
            last_status: ST_SUCCESS.into(),
            last_success: Some(now),
            last_verify_result: "failed".into(),
            points: vec![PointSummary::default()],
            ..Default::default()
        };
        assert_eq!(evaluate(&j, &st, now).level, HealthLevel::Critical);
    }
}
