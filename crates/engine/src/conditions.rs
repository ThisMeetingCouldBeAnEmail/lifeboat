//! Reasons a scheduled backup should wait for a better moment.

use crate::dest::connected_drives;
use crate::model::*;
use chrono::{DateTime, Local};
use std::fs;
use std::path::Path;
use std::process::Command;

/// True when a system battery (not a mouse or headset) is discharging.
pub fn on_battery() -> bool {
    on_battery_in(Path::new("/sys/class/power_supply"))
}

/// The test-friendly half of [`on_battery`]. Windows has no such folder: never on battery.
fn on_battery_in(dir: &Path) -> bool {
    let read = |p: &Path, f: &str| fs::read_to_string(p.join(f)).map(|s| s.trim().to_string()).unwrap_or_default();
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .any(|p| read(&p, "type") == "Battery" && read(&p, "scope") != "Device" && read(&p, "status") == "Discharging")
}

/// NetworkManager's verdict on the primary connection (1 = yes, 3 = guessed yes).
pub fn metered() -> bool {
    Command::new("busctl")
        .args(["get-property", "org.freedesktop.NetworkManager", "/org/freedesktop/NetworkManager", "org.freedesktop.NetworkManager", "Metered"])
        .output()
        .map(|o| matches!(String::from_utf8_lossy(&o.stdout).trim(), "u 1" | "u 3"))
        .unwrap_or(false)
}

/// Why a scheduled run of `job` should not start now; None = go ahead.
pub fn waiting_for(job: &Job, dest: Option<&Destination>, settings: &Settings, now: DateTime<Local>) -> Option<String> {
    if let Some(t) = settings.paused(now) {
        return Some(format!("paused until {}", t.format("%a %d %b %H:%M")));
    }
    if job.wait_for_power && on_battery() {
        return Some("waiting for mains power".into());
    }
    if let Some(d) = dest {
        if d.kind == DestKind::Removable && connected_drives(d).is_empty() {
            return Some("waiting for its drive to be plugged in".into());
        }
        if job.wait_for_unmetered && d.kind == DestKind::Smb && metered() {
            return Some("waiting for an unmetered connection".into());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_ignores_peripherals() {
        let t = tempfile::tempdir().unwrap();
        let dev = |name: &str, files: &[(&str, &str)]| {
            fs::create_dir_all(t.path().join(name)).unwrap();
            files.iter().for_each(|(f, v)| fs::write(t.path().join(name).join(f), format!("{v}\n")).unwrap());
        };
        dev("mouse", &[("type", "Battery"), ("scope", "Device"), ("status", "Discharging")]);
        dev("AC", &[("type", "Mains"), ("online", "0")]);
        assert!(!on_battery_in(t.path()));
        dev("BAT0", &[("type", "Battery"), ("status", "Discharging")]);
        assert!(on_battery_in(t.path()));
    }

    #[test]
    fn pause_expires() {
        let now = Local::now();
        let mut s = Settings { paused_until: Some(now + chrono::Duration::hours(1)), ..Default::default() };
        assert!(waiting_for(&Job::default(), None, &s, now).unwrap().starts_with("paused"));
        s.paused_until = Some(now - chrono::Duration::seconds(1));
        assert_eq!(waiting_for(&Job::default(), None, &s, now), None);
    }
}
