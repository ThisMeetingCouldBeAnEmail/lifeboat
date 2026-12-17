//! When jobs run, and whether a scheduled run was missed.

use crate::model::{Job, Schedule, ScheduleMode};
use crate::store::JobState;
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, TimeZone};

/// Reads "20:00". A time that cannot be read counts as midnight rather than stopping the schedule.
pub fn parse_hm(s: &str) -> (u32, u32) {
    let (h, m) = s.split_once(':').unwrap_or((s, ""));
    let hh = h.trim().parse::<u32>().ok().filter(|v| *v <= 23).unwrap_or(0);
    let mm = m.trim().parse::<u32>().ok().filter(|v| *v <= 59).unwrap_or(0);
    (hh, mm)
}

/// The run time on `day`, if the schedule runs on that day. A time that happens twice
/// when clocks go back means the first one; one that never happens means no run that day.
fn slot_on(day: NaiveDate, s: &Schedule) -> Option<DateTime<Local>> {
    let (h, m) = parse_hm(&s.time);
    let t = Local.from_local_datetime(&day.and_hms_opt(h, m, 0)?).earliest()?;
    if s.mode == ScheduleMode::Weekly && !s.days.contains(&(t.weekday().num_days_from_sunday() as u8)) {
        return None;
    }
    Some(t)
}

/// Next scheduled start strictly after `after`.
pub fn next_run(job: &Job, st: &JobState, after: DateTime<Local>) -> Option<DateTime<Local>> {
    if !job.enabled {
        return None;
    }
    let s = &job.schedule;
    match s.mode {
        ScheduleMode::Manual => None,
        ScheduleMode::Daily | ScheduleMode::Weekly => {
            let d0 = after.date_naive();
            (0..=8).filter_map(|d| slot_on(d0 + Duration::days(d), s)).find(|t| *t > after)
        }
        ScheduleMode::Interval => {
            let base = st.last_attempt.or(st.last_run).or(job.created).unwrap_or(after);
            let mut c = base + Duration::hours(s.every_hours.max(1) as i64);
            if c <= after {
                c = after;
            }
            Some(c)
        }
    }
}

/// Scheduled starts in (after, until], at most `max`.
pub fn upcoming(job: &Job, st: &JobState, after: DateTime<Local>, until: DateTime<Local>, max: usize) -> Vec<DateTime<Local>> {
    let mut out = Vec::new();
    let mut t = after;
    while out.len() < max {
        let Some(n) = (match (job.schedule.mode, out.last()) {
            (ScheduleMode::Interval, Some(_)) => Some(t + Duration::hours(job.schedule.every_hours.max(1) as i64)),
            _ => next_run(job, st, t),
        }) else {
            break;
        };
        if n > until {
            break;
        }
        out.push(n);
        t = n;
    }
    out
}

/// Latest scheduled start at or before `now`.
pub fn prev_slot(job: &Job, st: &JobState, now: DateTime<Local>) -> Option<DateTime<Local>> {
    let s = &job.schedule;
    match s.mode {
        ScheduleMode::Manual => None,
        ScheduleMode::Daily | ScheduleMode::Weekly => {
            let d0 = now.date_naive();
            (0..=8).filter_map(|d| slot_on(d0 - Duration::days(d), s)).find(|t| *t <= now)
        }
        ScheduleMode::Interval => {
            let base = st.last_attempt.or(st.last_run).or(job.created)?;
            let t = base + Duration::hours(s.every_hours.max(1) as i64);
            (t <= now).then_some(t)
        }
    }
}

/// Time the job last had a chance to run: its last scheduled attempt, last run, or creation.
fn baseline(job: &Job, st: &JobState) -> Option<DateTime<Local>> {
    [st.last_attempt, st.last_run, job.created].into_iter().flatten().max()
}

/// The scheduled start that has not happened yet, if any.
pub fn pending_slot(job: &Job, st: &JobState, now: DateTime<Local>) -> Option<DateTime<Local>> {
    if !job.enabled {
        return None;
    }
    let slot = prev_slot(job, st, now)?;
    match baseline(job, st) {
        Some(b) if b >= slot => None,
        _ => Some(slot),
    }
}

/// How late a scheduled run may start and still count as "on time".
pub const GRACE_MINUTES: i64 = 20;

/// Should the scheduler start this job now?
pub fn is_due(job: &Job, st: &JobState, now: DateTime<Local>) -> bool {
    match pending_slot(job, st, now) {
        None => false,
        Some(slot) => job.schedule.run_missed || now - slot <= Duration::minutes(GRACE_MINUTES),
    }
}

/// A scheduled run that did not happen (PC off, scheduler not installed, ...).
pub fn missed_since(job: &Job, st: &JobState, now: DateTime<Local>) -> Option<DateTime<Local>> {
    let slot = pending_slot(job, st, now)?;
    (now - slot > Duration::minutes(GRACE_MINUTES + 10)).then_some(slot)
}

/// Expected time between runs, for "no recent backup" warnings.
pub fn expected_interval(s: &Schedule) -> Option<Duration> {
    match s.mode {
        ScheduleMode::Manual => None,
        ScheduleMode::Daily => Some(Duration::days(1)),
        ScheduleMode::Weekly => {
            let n = s.days.len().max(1) as i64;
            Some(Duration::hours(7 * 24 / n).max(Duration::days(1)))
        }
        ScheduleMode::Interval => Some(Duration::hours(s.every_hours.max(1) as i64)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Local> {
        Local.from_local_datetime(&chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()).unwrap()
    }

    fn daily() -> Job {
        Job {
            schedule: Schedule { mode: ScheduleMode::Daily, time: "20:00".into(), days: vec![], every_hours: 0, run_missed: true },
            created: Some(at("2026-12-01 10:00")),
            ..Default::default()
        }
    }

    #[test]
    fn daily_next_and_due() {
        let j = daily();
        let st = JobState::default();
        assert_eq!(next_run(&j, &st, at("2026-12-01 10:00")), Some(at("2026-12-01 20:00")));
        assert!(!is_due(&j, &st, at("2026-12-01 19:59")));
        assert!(is_due(&j, &st, at("2026-12-01 20:03")));
        let st = JobState { last_attempt: Some(at("2026-12-01 20:01")), ..Default::default() };
        assert!(!is_due(&j, &st, at("2026-12-01 23:00")));
        assert!(is_due(&j, &st, at("2026-12-02 20:00")));
    }

    #[test]
    fn missed_runs() {
        let mut j = daily();
        let st = JobState { last_attempt: Some(at("2026-12-01 20:01")), ..Default::default() };
        // PC was off on the 2nd at 20:00, on again the 3rd at 09:00
        assert_eq!(missed_since(&j, &st, at("2026-12-03 09:00")), Some(at("2026-12-02 20:00")));
        assert!(is_due(&j, &st, at("2026-12-03 09:00")));
        j.schedule.run_missed = false;
        assert!(!is_due(&j, &st, at("2026-12-03 09:00")));
    }

    #[test]
    fn weekly_and_interval() {
        let mut j = daily();
        j.schedule.mode = ScheduleMode::Weekly;
        j.schedule.days = vec![5]; // Friday; 2026-12-01 is a Tuesday
        assert_eq!(next_run(&j, &JobState::default(), at("2026-12-01 10:00")), Some(at("2026-12-04 20:00")));
        j.schedule.mode = ScheduleMode::Interval;
        j.schedule.every_hours = 6;
        let st = JobState { last_attempt: Some(at("2026-12-01 10:00")), ..Default::default() };
        assert_eq!(next_run(&j, &st, at("2026-12-01 11:00")), Some(at("2026-12-01 16:00")));
        assert!(is_due(&j, &st, at("2026-12-01 16:05")));
    }

    #[test]
    fn upcoming_runs() {
        let mut j = daily();
        let days = |j: &Job| upcoming(j, &JobState::default(), at("2026-12-01 10:00"), at("2026-12-04 10:00"), 10).len();
        assert_eq!(days(&j), 3);
        j.schedule.mode = ScheduleMode::Interval;
        j.schedule.every_hours = 24;
        assert_eq!(days(&j), 3);
        j.enabled = false;
        assert_eq!(days(&j), 0);
    }

    #[test]
    fn disabled_or_manual_never_due() {
        let mut j = daily();
        j.enabled = false;
        assert!(!is_due(&j, &JobState::default(), at("2026-12-05 20:05")));
        j.enabled = true;
        j.schedule.mode = ScheduleMode::Manual;
        assert!(!is_due(&j, &JobState::default(), at("2026-12-05 20:05")));
    }
}
