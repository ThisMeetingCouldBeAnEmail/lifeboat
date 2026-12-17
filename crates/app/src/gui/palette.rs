//! Ctrl K: type what you want to do or the file you are missing.

use super::theme::*;
use super::{modal, App, Page, PAGES};
use eframe::egui::{self, pos2, vec2, Align2, CornerRadius, Key, Modifiers, Sense, Ui};
use lifeboat_core::launch::Task;

/// What has been typed and which line is chosen.
#[derive(Default)]
pub struct State {
    pub query: String,
    pub at: usize,
}

type Act = Box<dyn FnOnce(&mut App)>;

/// The commands and jobs that match what was typed.
fn commands(app: &App, q: &str) -> Vec<(String, &'static str, Act)> {
    let mut out: Vec<(String, &'static str, Act)> = Vec::new();
    for v in app.snap.jobs.iter() {
        let n = v.label();
        let (a, b, c, d) = (v.clone(), v.clone(), v.clone(), v.clone());
        match v.running.clone() {
            Some(s) => out.push((format!("Stop {n}"), "", Box::new(move |app| app.stop(&s)))),
            None => out.push((format!("Back up {n}"), "Starts now", Box::new(move |app| app.start(&a, Task::Backup { full: false })))),
        }
        if let Some(pt) = v.state.points.last().map(|p| p.id.clone()) {
            out.push((format!("Browse {n}"), "Newest restore point", Box::new(move |app| super::files::open(app, &b.job.id, &pt))));
        }
        out.push((format!("Edit {n}"), "", Box::new(move |app| app.editor = Some(super::job_editor::Editor::open(&app.snap, &c)))));
        if !v.state.points.is_empty() {
            out.push((format!("Rehearse a restore of {n}"), "", Box::new(move |app| app.start(&d, Task::Rehearse { point: None }))));
        }
    }
    out.push(("Back up all jobs".into(), "Starts now", Box::new(|app| app.back_up_all())));
    out.push(("New backup".into(), "Ctrl N", Box::new(|app| app.editor = Some(super::job_editor::Editor::new(&app.snap)))));
    for (i, (p, name)) in PAGES.iter().enumerate() {
        let hint = ["Ctrl 1", "Ctrl 2", "Ctrl 3", "Ctrl 4", "Ctrl 5", "Ctrl 6"][i];
        out.push((format!("Go to {name}"), hint, Box::new(|app| app.go(*p))));
    }
    if app.snap.settings.paused(app.now).is_some() {
        out.push(("Resume scheduled backups".into(), "", Box::new(|app| app.save_settings(|s| s.paused_until = None))));
    } else {
        out.push(("Pause scheduled backups".into(), "In Settings", Box::new(|app| app.go(Page::Settings))));
    }
    let words: Vec<String> = q.to_lowercase().split_whitespace().map(String::from).collect();
    out.retain(|(n, ..)| words.iter().all(|w| n.to_lowercase().contains(w)));
    let q = q.trim();
    let q = if q.to_lowercase().starts_with("find ") { q[5..].trim() } else { q };
    if q.len() >= 2 {
        for v in app.snap.jobs.iter().filter(|v| !v.state.points.is_empty()) {
            let (job, q) = (v.job.id.clone(), q.to_string());
            out.push((format!("Find \"{q}\" in {}", v.label()), "Every restore point", Box::new(move |app| super::files::search(app, &job, &q))));
        }
    }
    out
}

/// The command palette.
pub fn show(app: &mut App, ctx: &egui::Context) {
    let Some(mut st) = app.palette.take() else { return };
    let mut list = commands(app, &st.query);
    list.truncate(9);
    st.at = st.at.min(list.len().saturating_sub(1));
    let (up, down, enter, esc) = ctx.input_mut(|i| {
        (i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::ArrowDown), i.consume_key(Modifiers::NONE, Key::Enter), i.consume_key(Modifiers::NONE, Key::Escape))
    });
    if down {
        st.at = (st.at + 1).min(list.len().saturating_sub(1));
    }
    if up {
        st.at = st.at.saturating_sub(1);
    }
    let mut run = enter.then_some(st.at);
    let outside = modal(ctx, "palette", 560.0, |ui: &mut Ui| {
        let p = pal(ui);
        let r = field(ui, &mut st.query, "What do you want to do, or which file are you missing?", 560.0);
        r.request_focus();
        if r.changed() {
            st.at = 0;
        }
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.set_min_height(380.0);
        if list.is_empty() {
            note(ui, "Nothing matches.");
        }
        for (i, (name, hint, _)) in list.iter().enumerate() {
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
            if i == st.at || resp.hovered() {
                ui.painter().rect_filled(r, CornerRadius::same(9), if i == st.at { p.raised } else { fade(p.raised, 0.5) });
            }
            clipped(ui.painter(), pos2(r.left() + 12.0, r.center().y), name, body(14.0), p.text, r.width() - 170.0);
            text_at(ui.painter(), pos2(r.right() - 12.0, r.center().y), Align2::RIGHT_CENTER, hint, body(12.5), p.sub);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                run = Some(i);
            }
        }
    });
    if let Some(i) = run.filter(|i| *i < list.len()) {
        (list.swap_remove(i).2)(app);
    } else if !esc && !outside {
        app.palette = Some(st);
    }
}
