//! Which restore points to keep. Pure: works on point ids (`YYYYMMDD-HHMMSS[-n]`), so the
//! app can show the outcome of a policy before anything is deleted.

use crate::model::{Job, Thin};
use chrono::{Datelike, NaiveDateTime};
use std::collections::{BTreeSet, HashSet};

/// Which restore points to keep: the newest few, plus thinned-out older ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keep {
    /// The newest points, at least 1.
    pub latest: u32,
    pub thin: Thin,
}

impl From<u32> for Keep {
    fn from(latest: u32) -> Keep {
        Keep { latest, thin: Thin::default() }
    }
}

impl From<&Job> for Keep {
    fn from(j: &Job) -> Keep {
        Keep { latest: j.retention, thin: j.thin }
    }
}

/// When a restore point was made, read from its id (20261217-203000-…).
pub fn point_time(id: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(id.get(..15)?, "%Y%m%d-%H%M%S").ok()
}

/// Every id (oldest first, as given) with the reasons it is kept; no reasons = delete.
/// A point whose id holds no date is never deleted.
pub fn plan(ids: &[String], keep: &Keep, pinned: &BTreeSet<String>) -> Vec<(String, Vec<&'static str>)> {
    let mut out: Vec<(String, Vec<&'static str>)> = ids.iter().map(|i| (i.clone(), Vec::new())).collect();
    let n = out.len();
    for (_, why) in out.iter_mut().skip(n.saturating_sub(keep.latest.max(1) as usize)) {
        why.push("latest");
    }
    type Period = fn(&NaiveDateTime) -> (i32, u32);
    let rules: [(&'static str, u32, Period); 4] = [
        ("daily", keep.thin.daily, |t| (t.year(), t.ordinal())),
        ("weekly", keep.thin.weekly, |t| (t.iso_week().year(), t.iso_week().week())),
        ("monthly", keep.thin.monthly, |t| (t.year(), t.month())),
        ("yearly", keep.thin.yearly, |t| (t.year(), 0)),
    ];
    for (name, count, period) in rules {
        let mut seen = HashSet::new();
        for (id, why) in out.iter_mut().rev() {
            let Some(t) = point_time(id) else { continue };
            let p = period(&t);
            if seen.contains(&p) {
                continue;
            }
            if seen.len() == count as usize {
                break;
            }
            seen.insert(p);
            why.push(name);
        }
    }
    for (id, why) in &mut out {
        if pinned.contains(id) {
            why.push("pinned");
        }
        if point_time(id).is_none() {
            why.push("undated");
        }
    }
    out
}

impl Keep {
    /// "the last 7, then one a day for 14 days, one a week for 8 weeks"
    pub fn describe(&self) -> String {
        let mut s = if self.latest <= 1 { "the latest backup".to_string() } else { format!("the last {} backups", self.latest) };
        let t = &self.thin;
        let parts: Vec<String> = [(t.daily, "day"), (t.weekly, "week"), (t.monthly, "month"), (t.yearly, "year")]
            .iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, unit)| if *n == 1 { format!("one from the last {unit}") } else { format!("one a {unit} for {n} {unit}s") })
            .collect();
        if !parts.is_empty() {
            s.push_str(", plus ");
            s.push_str(&parts.join(", "));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(ids: &[String], k: Keep, pins: &[&str]) -> Vec<String> {
        plan(ids, &k, &pins.iter().map(|s| s.to_string()).collect()).into_iter().filter(|(_, w)| !w.is_empty()).map(|(i, _)| i).collect()
    }

    #[test]
    fn latest_only_is_the_old_behaviour() {
        let ids: Vec<String> = (1..=5).map(|d| format!("202612{d:02}-200000")).collect();
        assert_eq!(kept(&ids, 2.into(), &[]), ids[3..]);
        assert_eq!(kept(&ids, 0.into(), &[]), ids[4..], "never deletes everything");
        assert_eq!(kept(&ids, 99.into(), &[]), ids);
    }

    #[test]
    fn thinning_keeps_the_newest_of_each_period() {
        // twice a day for 60 days from 1 October
        let d0 = chrono::NaiveDate::from_ymd_opt(2026, 10, 1).unwrap();
        let ids: Vec<String> = (0..60).flat_map(|d| ["080000", "200000"].map(|h| format!("{}-{h}", (d0 + chrono::Duration::days(d)).format("%Y%m%d")))).collect();
        let k = Keep { latest: 3, thin: Thin { daily: 4, weekly: 3, monthly: 2, yearly: 1 } };
        let got = kept(&ids, k, &["20261005-080000"]);
        assert_eq!(
            got,
            // pin, end of October (month), two Sundays (weeks), then 4 days with the last 3 points
            ["20261005-080000", "20261031-200000", "20261115-200000", "20261122-200000", "20261126-200000", "20261127-200000", "20261128-200000", "20261129-080000", "20261129-200000"]
        );
    }

    #[test]
    fn undated_points_stay() {
        let ids = vec!["oddball".to_string(), "20261201-200000".into(), "20261202-200000-2".into()];
        assert_eq!(kept(&ids, 1.into(), &[]), ["oddball", "20261202-200000-2"]);
    }

    #[test]
    fn describes_itself() {
        let k = Keep { latest: 7, thin: Thin { daily: 14, weekly: 0, monthly: 1, yearly: 0 } };
        assert_eq!(k.describe(), "the last 7 backups, plus one a day for 14 days, one from the last month");
    }
}
