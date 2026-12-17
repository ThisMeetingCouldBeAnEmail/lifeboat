//! Jobs: one line each, with everything worth comparing side by side.

use super::job_editor::Editor;
use super::menu::job_menu;
use super::theme::*;
use super::timeline::{job_card, job_glyph, lane_status, when_cap};
use super::App;
use eframe::egui::{self, pos2, vec2, Align2, CornerRadius, Rect, Sense, Stroke, Ui};
use lifeboat_core::snapshot::{when, JobView};
use lifeboat_engine::health::HealthLevel;
use lifeboat_engine::model::*;
use lifeboat_engine::store;

/// The columns of the Jobs table, each sortable.
#[derive(Default, Clone, Copy, PartialEq)]
enum Col {
    #[default]
    Name,
    State,
    Last,
    Next,
    Place,
    Points,
    Size,
}

/// Sort order of the table.
#[derive(Default)]
pub struct State {
    sort: Col,
    down: bool,
}

// Height of one job's line.
const ROW: f32 = 52.0;

/// Columns that fit, with their left edge and width.
fn columns(w: f32) -> Vec<(Col, &'static str, f32, f32)> {
    let mut cols = vec![(Col::Name, "Job", 0.24), (Col::State, "State", 0.2), (Col::Last, "Last backup", 0.15), (Col::Next, "Next", 0.15)];
    if w > 720.0 {
        cols.push((Col::Place, "Place", 0.14));
    }
    if w > 860.0 {
        cols.extend([(Col::Points, "Points", 0.07), (Col::Size, "Stored", 0.09)]);
    }
    let sum: f32 = cols.iter().map(|c| c.2).sum();
    let mut x = 0.0;
    cols.into_iter()
        .map(|(c, n, f)| {
            let cw = f / sum * w;
            x += cw;
            (c, n, x - cw, cw)
        })
        .collect()
}

/// The Status column: running, or how the job stands.
fn state(v: &JobView, now: chrono::DateTime<chrono::Local>) -> (String, HealthLevel) {
    if v.running.is_some() || v.waiting.is_some() || v.health.level >= HealthLevel::Warning {
        lane_status(v, now)
    } else if v.state.points.is_empty() {
        ("No backup yet".into(), HealthLevel::Unknown)
    } else if !v.job.enabled {
        ("Switched off".into(), HealthLevel::Unknown)
    } else {
        ("Backed up".into(), HealthLevel::Ok)
    }
}

/// The Jobs page.
pub fn show(app: &mut App, ui: &mut Ui) {
    let snap = app.snap.clone();
    let p = pal(ui);
    let now = app.now;
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        let mut list: Vec<&JobView> = snap.jobs.iter().collect();
        match app.jobs.sort {
            Col::Name => list.sort_by_key(|v| v.label().to_lowercase()),
            Col::State => list.sort_by_key(|v| std::cmp::Reverse(v.health.level)),
            Col::Last => list.sort_by_key(|v| std::cmp::Reverse(v.state.last_success)),
            Col::Next => list.sort_by_key(|v| (v.health.next_run.is_none(), v.health.next_run)),
            Col::Place => list.sort_by_key(|v| v.place.as_ref().map(|d| d.name.to_lowercase())),
            Col::Points => list.sort_by_key(|v| std::cmp::Reverse(v.state.points.len())),
            Col::Size => list.sort_by_key(|v| std::cmp::Reverse(v.state.repo_bytes)),
        }
        if app.jobs.down {
            list.reverse();
        }
        egui::Frame::new().fill(p.surface).corner_radius(CornerRadius::same(RADIUS)).inner_margin(6).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let w = ui.available_width();
            let cols = columns(w - 20.0);
            let (head, _) = ui.allocate_exact_size(vec2(w, 32.0), Sense::hover());
            for (c, name, x, cw) in &cols {
                let r = Rect::from_min_size(pos2(head.left() + 12.0 + x, head.top()), vec2(*cw, 32.0));
                let resp = ui.interact(r, ui.id().with(("head", *name)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("Sort by {name}")));
                let on = app.jobs.sort == *c;
                let t = text_at(ui.painter(), pos2(r.left(), r.center().y), Align2::LEFT_CENTER, name, body(12.5), if on || resp.hovered() { p.text } else { p.sub });
                if on {
                    let (c, d) = (pos2(t.right() + 9.0, r.center().y), if app.jobs.down { -2.0 } else { 2.0 });
                    ui.painter().add(egui::Shape::line(vec![c + vec2(-3.5, -d), c + vec2(0.0, d), c + vec2(3.5, -d)], Stroke::new(1.5_f32, p.sub)));
                }
                if resp.clicked() {
                    app.jobs.down = on && !app.jobs.down;
                    app.jobs.sort = *c;
                }
            }
            for v in list {
                let (r, resp) = ui.allocate_exact_size(vec2(w, ROW), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, v.label()));
                let on = app.timeline.job == v.job.id;
                if on || resp.hovered() {
                    ui.painter().rect_filled(r.shrink2(vec2(0.0, 1.0)), CornerRadius::same(9), if on { p.raised } else { fade(p.raised, 0.5) });
                }
                focus_ring(ui, &resp, r.shrink(2.0), 9);
                let y = r.center().y;
                let (st, level) = state(v, now);
                for (c, _, x, cw) in &cols {
                    let (x, cw) = (r.left() + 12.0 + x, cw - 10.0);
                    let cell = |s: &str, col| clipped(ui.painter(), pos2(x, y), s, body(13.5), col, cw);
                    match c {
                        Col::Name => {
                            paint_tile(ui.painter(), Rect::from_center_size(pos2(x + 14.0, y), vec2(28.0, 28.0)), job_glyph(&v.job), p.hue(&v.job.id), p.bg);
                            clipped(ui.painter(), pos2(x + 38.0, y - 9.0), &v.label(), semi(14.0), p.text, cw - 38.0);
                            clipped(ui.painter(), pos2(x + 38.0, y + 9.0), &v.job.schedule.describe(), body(12.5), p.sub, cw - 38.0);
                        }
                        Col::State => {
                            let m = pos2(x + 8.0, y);
                            if v.running.is_some() {
                                egui::Spinner::new().color(p.accent).paint_at(ui, Rect::from_center_size(m, vec2(16.0, 16.0)));
                            } else {
                                level_mark(ui.painter(), m, 16.0, level, &p);
                            }
                            clipped(ui.painter(), pos2(x + 23.0, y), &st, body(13.5), if level >= HealthLevel::Warning { p.level(level) } else { p.text }, cw - 23.0);
                        }
                        Col::Last => cell(&v.state.last_success.map(|t| human_age(t, now)).unwrap_or_else(|| "Never".into()), p.text),
                        Col::Next => cell(&v.health.next_run.filter(|_| v.job.enabled).map(|t| when_cap(t, now)).unwrap_or_else(|| "By hand".into()), p.sub),
                        Col::Place => cell(v.place.as_ref().map(|d| d.name.as_str()).unwrap_or("None"), p.sub),
                        Col::Points => cell(&v.state.points.len().to_string(), p.sub),
                        Col::Size => cell(&human_bytes(v.state.repo_bytes), p.sub),
                    }
                }
                if resp.clicked() || resp.secondary_clicked() {
                    if !on {
                        app.timeline.pick = None;
                    }
                    app.timeline.job = v.job.id.clone();
                }
                if resp.double_clicked() {
                    app.editor = Some(Editor::open(&app.snap, v));
                }
                resp.on_hover_cursor(egui::CursorIcon::PointingHand).context_menu(|ui| job_menu(app, ui, v));
            }
        });
        ui.add_space(6.0);
        let Some(v) = snap.job(&app.timeline.job) else { return };
        let w = ui.available_width();
        let right = (w * 0.42).clamp(320.0, 460.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            ui.allocate_ui_with_layout(vec2(w - right - 14.0, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| group(ui, |ui| runs(app, ui, v)));
            ui.allocate_ui_with_layout(vec2(right, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                job_card(app, ui, v)
            });
        });
        ui.add_space(24.0);
    });
}

/// The last few runs of a job, as small coloured marks.
fn runs(app: &mut App, ui: &mut Ui, v: &JobView) {
    let p = pal(ui);
    let snap = app.snap.clone();
    strong(ui, "Latest runs");
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.add_space(4.0);
    let mut any = false;
    for s in snap.sessions.iter().filter(|s| s.job_id == v.job.id).take(7) {
        any = true;
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
        let name = super::activity::title(&s.kind);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{name}, open the log")));
        if resp.hovered() {
            ui.painter().rect_filled(r.expand2(vec2(8.0, 0.0)), CornerRadius::same(8), fade(p.raised, 0.6));
        }
        focus_ring(ui, &resp, r, 8);
        let y = r.center().y;
        if s.display_status() == store::ST_RUNNING {
            egui::Spinner::new().color(p.accent).paint_at(ui, Rect::from_center_size(pos2(r.left() + 8.0, y), vec2(16.0, 16.0)));
        } else {
            level_mark(ui.painter(), pos2(r.left() + 8.0, y), 16.0, status_level(s.display_status()), &p);
        }
        clipped(ui.painter(), pos2(r.left() + 26.0, y), name, body(13.5), p.text, r.width() - 220.0);
        let t = s.start.map(|t| when(t, app.now)).unwrap_or_default();
        text_at(ui.painter(), pos2(r.right() - 64.0, y), Align2::RIGHT_CENTER, t, body(12.5), p.sub);
        text_at(ui.painter(), pos2(r.right(), y), Align2::RIGHT_CENTER, human_duration(s.duration_secs()), body(12.5), p.faint);
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Open the log").clicked() {
            super::activity::open(app, &s.id);
        }
    }
    if !any {
        note(ui, "This job has not run yet.");
    }
}
