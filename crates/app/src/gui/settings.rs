//! Settings: whole-app switches. Everything about one job is in its editor.

use lifeboat_engine::errors::tell;
use super::theme::*;
use super::App;
use chrono::{Duration, NaiveTime, TimeZone};
use eframe::egui::{self, Ui};
use lifeboat_core::snapshot::when;
use lifeboat_core::{edit, recovery, system};
use lifeboat_engine::model::*;

/// The Settings page.
pub fn show(app: &mut App, ui: &mut Ui) {
    let snap = app.snap.clone();
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        let side = ((ui.available_width() - 820.0) / 2.0).max(0.0);
        ui.horizontal_top(|ui| {
            ui.add_space(side);
            ui.vertical(|ui| {
                ui.set_width(820.0_f32.min(ui.available_width()));
                sections(app, ui, &snap);
            });
        });
    });
}

/// Notifications, schedule, appearance, the recovery sheet and the scheduler's state.
fn sections(app: &mut App, ui: &mut Ui, snap: &lifeboat_core::snapshot::Snapshot) {
    let p = pal(ui);
    group_title(ui, "Running");
    group(ui, |ui| {
        let mut on = snap.facts.scheduler;
        if switch_row(ui, "Scheduled backups", "A small timer looks for due backups every 5 minutes, also when this window is closed", &mut on) {
            let w = app.watcher_poke();
            app.background(
                "Saving",
                move || {
                    let r = system::install_scheduler(!on);
                    w();
                    r
                },
                |app, r| match r {
                    Ok(s) => app.ok(s),
                    Err(e) => app.err(tell(&e)),
                },
            );
        }
        hairline(ui);
        let paused = snap.settings.paused(app.now);
        let text = match paused {
            Some(t) => format!("Paused until {}. Backups you start yourself still run", when(t, app.now)),
            None => "For travel, gaming or a big download. They resume by themselves".into(),
        };
        row(ui, "Pause", &text, |ui| {
            if paused.is_some() {
                if button(ui, "Resume now", Kind::Normal).clicked() {
                    app.save_settings(|s| s.paused_until = None);
                }
                return;
            }
            let now = app.now;
            let eight = |days: i64| chrono::Local.from_local_datetime(&(now.date_naive() + Duration::days(days)).and_time(NaiveTime::from_hms_opt(8, 0, 0).unwrap())).earliest();
            for (name, until) in [("A week", eight(7)), ("Until tomorrow", eight(1)), ("3 hours", Some(now + Duration::hours(3)))] {
                if button(ui, name, Kind::Normal).clicked() {
                    app.save_settings(|s| s.paused_until = until);
                }
            }
        });
    });

    group_title(ui, "Notifications");
    group(ui, |ui| {
        let (mut bad, mut good) = (snap.settings.notify_failures, snap.settings.notify_success);
        if switch_row(ui, "When something goes wrong", "Failed, missed or unusual backups", &mut bad) {
            app.save_settings(|s| s.notify_failures = bad);
        }
        hairline(ui);
        if switch_row(ui, "When a scheduled backup finishes", "", &mut good) {
            app.save_settings(|s| s.notify_success = good);
        }
    });

    group_title(ui, "For the worst day");
    group(ui, |ui| {
        row(ui, "Recovery sheet", "One page that explains how to get everything back on a new PC. It holds no passwords. Print it or keep it on your phone", |ui| {
            if button(ui, "Save as a file", Kind::Normal).clicked() {
                let s = sheet(app);
                app.pick_folder("", move |app, dir| {
                    let f = std::path::Path::new(&dir).join("Lifeboat recovery sheet.txt");
                    match std::fs::write(&f, s) {
                        Ok(()) => app.ok(format!("Saved to {}", f.display())),
                        Err(e) => app.err(format!("The sheet was not saved: {}", lifeboat_engine::errors::reason(&e))),
                    }
                });
            }
            if button(ui, "Copy", Kind::Normal).clicked() {
                ui.ctx().copy_text(sheet(app));
                app.ok("Recovery sheet copied");
            }
        });
    });

    group_title(ui, "Look");
    group(ui, |ui| {
        row(ui, "Appearance", "", |ui| {
            let mut a = snap.settings.appearance;
            if segments(ui, &mut a, &[(Appearance::System, "Like the desktop"), (Appearance::Light, "Light"), (Appearance::Dark, "Dark")]) {
                app.save_settings(|s| s.appearance = a);
            }
        });
        hairline(ui);
        let mut keep = snap.settings.keep_sessions as u32;
        row(ui, "Logs to keep", "Per job. Restore points are not affected", |ui| {
            let r = number(ui, &mut keep, 10..=500, "runs", "");
            if r.drag_stopped() || (r.changed() && !r.dragged()) {
                app.save_settings(|s| s.keep_sessions = keep as usize);
            }
        });
    });

    if snap.facts.legacy_present {
        group_title(ui, "Lifeboat 3");
        group(ui, |ui| {
            row(ui, "Import jobs from Lifeboat 3", "Asks for your administrator password. Existing jobs are not changed", |ui| {
                if button(ui, "Import", Kind::Normal).clicked() {
                    app.background("Importing", edit::import_legacy, |app, r| {
                        app.refresh();
                        match r {
                            Ok(s) => app.ok(s),
                            Err(e) => app.err(tell(&e)),
                        }
                    });
                }
            });
        });
    }
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.add_space(6.0);
        logo(ui, 20.0);
        ui.label(txt(format!("Lifeboat {}. Your files stay yours: no account, no cloud, no tracking.", lifeboat_engine::VERSION), body(13.0), p.sub));
    });
    ui.add_space(30.0);
}

/// The recovery sheet for every job.
pub fn sheet(app: &App) -> String {
    let jobs: Vec<_> = app.snap.jobs.iter().map(|v| (&v.job, v.place.as_ref())).collect();
    recovery::sheet(&jobs)
}
