//! The side menu and the action bar. The menu says where you are and how things stand;
//! the bar holds what can be done with the chosen job. Pages keep neither for themselves.

use super::activity::Show;
use super::job_editor::Editor;
use super::theme::*;
use super::timeline::{job_glyph, lane_status, Pick};
use super::{App, Page};
use chrono::Duration;
use eframe::egui::{self, pos2, vec2, Align2, CornerRadius, Margin, Rect, Response, Sense, Stroke, Ui};
use lifeboat_core::edit::Edit;
use lifeboat_core::launch::Task;
use lifeboat_core::snapshot::{when, JobView};
use lifeboat_engine::health::HealthLevel;
use lifeboat_engine::model::*;

// The menu's width, open and folded to icons.
const WIDE: f32 = 224.0;
const SLIM: f32 = 64.0;

/// Narrow windows get a strip of icons instead of the whole menu.
fn slim(ctx: &egui::Context) -> bool {
    ctx.screen_rect().width() < 1120.0
}

/// One line of the side menu.
struct Item<'a> {
    glyph: Option<Glyph>,
    name: &'a str,
    /// Right side: a count or a percentage, and its colour.
    tail: String,
    tone: Option<egui::Color32>,
    on: bool,
    hint: &'a str,
}

/// Draws one menu line, with its badge and highlight.
fn item(ui: &mut Ui, it: Item) -> Response {
    let p = pal(ui);
    let slim = slim(ui.ctx());
    let h = if it.glyph.is_some() { 34.0 } else { 28.0 };
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, it.on, format!("{} {}", it.name, it.tail)));
    if it.on || resp.hovered() {
        ui.painter().rect_filled(r, CornerRadius::same(9), if it.on { p.menu_on } else { fade(p.menu_on, 0.5) });
    }
    focus_ring(ui, &resp, r, 9);
    let ink = if it.on { p.accent } else { p.sub };
    let c = r.center().y;
    if slim {
        if let Some(g) = it.glyph {
            glyph(ui.painter(), Rect::from_center_size(r.center(), vec2(18.0, 18.0)), g, ink);
        }
        if let Some(t) = it.tone {
            ui.painter().circle_filled(pos2(r.right() - 9.0, r.top() + 9.0), 4.0, t);
        }
        return resp.on_hover_text(if it.tail.is_empty() { it.name.to_string() } else { format!("{}: {}", it.name, it.tail) }).on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    if let Some(g) = it.glyph {
        glyph(ui.painter(), Rect::from_center_size(pos2(r.left() + 20.0, c), vec2(17.0, 17.0)), g, ink);
    }
    let font = if it.on { semi(14.0) } else { body(if it.glyph.is_some() { 14.0 } else { 13.5 }) };
    let strong = it.on || it.glyph.is_some();
    clipped(ui.painter(), pos2(r.left() + 40.0, c), it.name, font, if strong { p.text } else { p.sub }, r.width() - 92.0);
    text_at(ui.painter(), pos2(r.right() - 12.0, c), Align2::RIGHT_CENTER, &it.tail, if it.tone.is_some() { semi(13.0) } else { body(13.0) }, it.tone.unwrap_or(p.faint));
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if it.hint.is_empty() { resp } else { resp.on_hover_text(it.hint) }
}

/// The side menu.
pub fn side(app: &mut App, ctx: &egui::Context) {
    let p = palette(ctx.style().visuals.dark_mode);
    let slim = slim(ctx);
    let frame = egui::Frame::new().fill(p.menu).inner_margin(Margin { left: 10, right: 10, top: 14, bottom: 12 });
    egui::SidePanel::left("menu").exact_width(if slim { SLIM } else { WIDE }).resizable(false).show_separator_line(false).frame(frame).show(ctx, |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            logo(ui, 26.0);
            if !slim {
                ui.add_space(2.0);
                ui.label(txt("Lifeboat", display(17.0), p.text));
            }
        });
        ui.add_space(10.0);
        if search(ui, slim).clicked() {
            app.palette = Some(Default::default());
        }
        ui.add_space(8.0);
        egui::TopBottomPanel::bottom("menu-foot").show_separator_line(false).frame(egui::Frame::new()).show_inside(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            foot(app, ui, slim);
        });
        egui::ScrollArea::vertical().id_salt("menu").auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            tree(app, ui, slim);
        });
    });
}

/// The search box at the top of the menu; it opens the command palette.
fn search(ui: &mut Ui, slim: bool) -> Response {
    let p = pal(ui);
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Search"));
    ui.painter().rect_filled(r, CornerRadius::same(9), if resp.hovered() { p.lifted } else { p.menu_on });
    focus_ring(ui, &resp, r, 9);
    let x = if slim { r.center().x } else { r.left() + 20.0 };
    glyph(ui.painter(), Rect::from_center_size(pos2(x, r.center().y), vec2(15.0, 15.0)), Glyph::Search, p.sub);
    if !slim {
        text_at(ui.painter(), pos2(r.left() + 40.0, r.center().y), Align2::LEFT_CENTER, "Search", body(14.0), p.sub);
        text_at(ui.painter(), pos2(r.right() - 12.0, r.center().y), Align2::RIGHT_CENTER, "Ctrl K", body(12.0), p.faint);
    }
    resp.on_hover_text("Find a file or an action").on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The pages, with every job listed below Jobs so it is one click away.
fn tree(app: &mut App, ui: &mut Ui, slim: bool) {
    let p = pal(ui);
    let snap = app.snap.clone();
    let here = |pg: Page| app.page == pg && app.editor.is_none();
    let worst = snap.jobs.iter().map(|v| v.health.level).max().unwrap_or(HealthLevel::Unknown);
    let need = snap.jobs.iter().filter(|v| v.health.level >= HealthLevel::Warning).count();
    let mut to = None;

    if item(ui, Item { glyph: Some(Glyph::Clock), name: "Timeline", tail: String::new(), tone: None, on: here(Page::Timeline), hint: "Ctrl 1" }).clicked() {
        to = Some(Page::Timeline);
    }
    let tone = (need > 0).then(|| p.level(worst));
    let tail = if need > 0 { format!("{need} of {}", snap.jobs.len()) } else { snap.jobs.len().to_string() };
    let hint = if need > 0 { "Jobs that need a look. Ctrl 2" } else { "Ctrl 2" };
    if item(ui, Item { glyph: Some(Glyph::List), name: "Jobs", tail, tone, on: here(Page::Jobs), hint }).clicked() {
        to = Some(Page::Jobs);
    }
    if item(ui, Item { glyph: Some(Glyph::Folder), name: "Files", tail: String::new(), tone: None, on: here(Page::Files), hint: "Ctrl 3" }).clicked() {
        to = Some(Page::Files);
    }

    // activity, with the last day counted by how it went
    let since = app.now - Duration::hours(24);
    let count = |w: Show| snap.sessions.iter().filter(|s| w.fits(s) && super::activity::recent(s, since)).count();
    let filtered = here(Page::Activity) && app.activity.day && app.activity.show != Show::All && app.activity.job.is_empty();
    let failed = count(Show::Failed);
    let tone = (slim && failed > 0).then_some(p.bad);
    if item(ui, Item { glyph: Some(Glyph::Pulse), name: "Activity", tail: String::new(), tone, on: here(Page::Activity) && (slim || !filtered), hint: "Every run and its log. Ctrl 4" }).clicked() {
        app.activity.clear_filter();
        to = Some(Page::Activity);
    }
    if !slim {
        ui.allocate_ui(vec2(ui.available_width(), 18.0), |ui| {
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
            text_at(ui.painter(), pos2(r.left() + 40.0, r.center().y), Align2::LEFT_CENTER, "Last 24 hours", body(12.0), p.faint);
        });
        for w in [Show::Running, Show::Fine, Show::Warnings, Show::Failed] {
            let n = count(w);
            let tone = match w {
                _ if n == 0 => None,
                Show::Warnings => Some(p.warn),
                Show::Failed => Some(p.bad),
                _ => Some(p.accent),
            };
            let on = filtered && app.activity.show == w;
            if item(ui, Item { glyph: None, name: w.name(), tail: n.to_string(), tone, on, hint: "" }).clicked() {
                app.activity.clear_filter();
                app.activity.show = w;
                app.activity.day = true;
                to = Some(Page::Activity);
            }
        }
        ui.add_space(4.0);
    }

    let full = |v: &lifeboat_core::snapshot::PlaceView| (v.total > 0).then(|| 1.0 - v.free as f32 / v.total as f32);
    let tone_of = |f: f32| if f > 0.95 { Some(p.bad) } else if f > 0.85 { Some(p.warn) } else { None };
    let tone = snap.places.iter().filter_map(full).fold(0.0, f32::max);
    if item(ui, Item { glyph: Some(Glyph::Disk), name: "Places", tail: String::new(), tone: tone_of(tone).filter(|_| slim), on: here(Page::Places), hint: "Where backups live. Ctrl 5" }).clicked() {
        to = Some(Page::Places);
    }
    if !slim {
        for v in &snap.places {
            let f = full(v);
            let tail = f.map(|f| format!("{:.0} %", f * 100.0)).unwrap_or_default();
            let hint = if f.is_some() { format!("{} free of {}", human_bytes(v.free), human_bytes(v.total)) } else { String::new() };
            if item(ui, Item { glyph: None, name: &v.place.name, tail, tone: f.and_then(tone_of), on: false, hint: &hint }).clicked() {
                app.places.show = Some(v.place.id.clone());
                to = Some(Page::Places);
            }
        }
    }
    if let Some(pg) = to {
        app.go(pg);
    }
}

/// What is happening right now, and the settings.
fn foot(app: &mut App, ui: &mut Ui, slim: bool) {
    let p = pal(ui);
    let snap = app.snap.clone();
    if !slim {
        let running: Vec<_> = snap.running().collect();
        let (line, sub, level, frac) = if let Some((_, what)) = app.working.last().filter(|_| running.is_empty()) {
            (format!("{what}…"), String::new(), HealthLevel::Ok, None)
        } else if let Some(s) = running.first() {
            let name = if running.len() > 1 { format!("{} jobs running", running.len()) } else { s.job_name.clone() };
            let sub = snap.job(&s.job_id).map(|v| lane_status(v, app.now).0).unwrap_or_default();
            (name, sub, HealthLevel::Ok, Some(s.progress.fraction()))
        } else if let Some(t) = snap.settings.paused(app.now) {
            ("Paused".into(), format!("until {}", when(t, app.now)), HealthLevel::Warning, None)
        } else if !snap.facts.scheduler && snap.jobs.iter().any(|v| v.job.scope == Scope::User && v.job.enabled && v.health.next_run.is_some()) {
            ("Schedule is off".into(), "Backups only run by hand".into(), HealthLevel::Warning, None)
        } else if let Some(t) = snap.jobs.iter().filter_map(|v| v.health.next_run).min() {
            ("Schedule is on".into(), format!("Next {}", when(t, app.now)), HealthLevel::Ok, None)
        } else {
            ("Nothing planned".into(), String::new(), HealthLevel::Unknown, None)
        };
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{line}, {sub}")));
        if resp.hovered() {
            ui.painter().rect_filled(r, CornerRadius::same(9), fade(p.menu_on, 0.5));
        }
        focus_ring(ui, &resp, r, 9);
        let mark = Rect::from_center_size(pos2(r.left() + 20.0, r.center().y), vec2(16.0, 16.0));
        if !running.is_empty() || !app.working.is_empty() {
            egui::Spinner::new().color(p.accent).paint_at(ui, mark);
        } else {
            level_mark(ui.painter(), mark.center(), 16.0, level, &p);
        }
        let y = if sub.is_empty() { r.center().y } else { r.center().y - 9.0 };
        clipped(ui.painter(), pos2(r.left() + 40.0, y), &line, semi(13.0), p.text, r.width() - 50.0);
        clipped(ui.painter(), pos2(r.left() + 40.0, r.center().y + 8.5), &sub, body(12.0), p.sub, r.width() - 50.0);
        if let Some(f) = frac {
            let b = Rect::from_min_size(pos2(r.left() + 40.0, r.bottom() - 4.0), vec2(r.width() - 52.0, 3.0));
            ui.painter().rect_filled(b, CornerRadius::same(2), p.raised);
            ui.painter().rect_filled(Rect::from_min_size(b.min, vec2(b.width() * f.clamp(0.0, 1.0), 3.0)), CornerRadius::same(2), p.accent);
        }
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            if let Some(s) = running.first() {
                super::activity::open(app, &s.id);
            } else {
                app.go(Page::Settings);
            }
        }
        ui.add_space(4.0);
    }
    let on = app.page == Page::Settings && app.editor.is_none();
    if item(ui, Item { glyph: Some(Glyph::Sliders), name: "Settings", tail: String::new(), tone: None, on, hint: "Ctrl 6" }).clicked() {
        app.go(Page::Settings);
    }
}

// ------------------------------------------------------------------ the action bar

// Height of the action bar's buttons.
const TOOL_H: f32 = 50.0;

/// One button of the action bar, icon above its name.
fn tool(ui: &mut Ui, g: Glyph, name: &str, hint: &str, main: bool) -> Response {
    let p = pal(ui);
    let gal = ui.painter().layout_no_wrap(name.to_string(), if main { semi(12.5) } else { body(12.5) }, egui::Color32::PLACEHOLDER);
    let (r, resp) = ui.allocate_exact_size(vec2((gal.size().x + 18.0).max(56.0), TOOL_H), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), name));
    let hot = resp.hovered();
    let fill = match (main, hot) {
        (true, true) => p.accent.lerp_to_gamma(p.text, 0.18),
        (true, false) => p.accent,
        (false, true) => p.raised,
        _ => egui::Color32::TRANSPARENT,
    };
    ui.painter().rect_filled(r, CornerRadius::same(10), fill);
    focus_ring(ui, &resp, r, 10);
    let ink = if main { p.on_accent } else { p.text };
    glyph(ui.painter(), Rect::from_center_size(pos2(r.center().x, r.top() + 17.0), vec2(17.0, 17.0)), g, ink);
    ui.painter().galley(pos2(r.center().x - gal.size().x / 2.0, r.bottom() - 10.0 - gal.size().y / 2.0 - 1.0), gal, ink);
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if hint.is_empty() { resp } else { resp.on_hover_text(hint).on_disabled_hover_text(hint) }
}

/// A thin line between groups of buttons.
fn split(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(9.0, TOOL_H), Sense::hover());
    ui.painter().vline(r.center().x, r.shrink2(vec2(0.0, 9.0)).y_range(), Stroke::new(1.0_f32, pal(ui).line));
}

/// What can be done with the chosen job.
pub fn actions(app: &mut App, ui: &mut Ui) {
    let p = pal(ui);
    let snap = app.snap.clone();
    let Some(v) = snap.job(&app.timeline.job) else { return };
    let w = ui.available_width();
    egui::Frame::new().fill(p.surface).corner_radius(CornerRadius::same(RADIUS)).inner_margin(Margin::symmetric(8, 6)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.set_width(w - 16.0);
            ui.add_space(6.0);
            let name_w = (w - 730.0).clamp(0.0, 190.0);
            let (r, resp) = ui.allocate_exact_size(vec2(34.0 + if name_w > 60.0 { name_w + 14.0 } else { 6.0 }, TOOL_H), Sense::hover());
            paint_tile(ui.painter(), Rect::from_center_size(pos2(r.left() + 17.0, r.center().y), vec2(34.0, 34.0)), job_glyph(&v.job), p.hue(&v.job.id), p.bg);
            if name_w > 60.0 {
                let x = r.left() + 45.0;
                clipped(ui.painter(), pos2(x, r.center().y - 9.0), &v.label(), semi(14.0), p.text, name_w);
                let to = v.place.as_ref().map(|d| format!("to {}", d.name)).unwrap_or_else(|| "no place".into());
                clipped(ui.painter(), pos2(x, r.center().y + 9.5), &to, body(12.5), p.sub, name_w);
            }
            resp.on_hover_text(format!("{}, {}", v.label(), v.job.schedule.describe()));
            split(ui);
            match &v.running {
                Some(s) => {
                    if tool(ui, Glyph::Stop, "Stop", "What is already copied is kept for the next run", false).clicked() {
                        app.stop(s);
                    }
                }
                None => {
                    if tool(ui, Glyph::Play, "Back up", "Back up this job now", true).clicked() {
                        app.start(v, Task::Backup { full: false });
                    }
                }
            }
            let idle = v.running.is_none();
            let has = !v.state.points.is_empty();
            let why = |t: &'static str| if !has { "Needs a restore point first" } else if !idle { "Wait until the current run is done" } else { t };
            ui.add_enabled_ui(has, |ui| {
                if tool(ui, Glyph::Back, "Restore", if has { "Browse the chosen moment and take files back" } else { "Needs a restore point first" }, false).clicked() {
                    let id = match &app.timeline.pick {
                        Some(Pick::Point(id)) if app.page == Page::Timeline => id.clone(),
                        _ => v.state.points.last().map(|p| p.id.clone()).unwrap_or_default(),
                    };
                    super::files::open(app, &v.job.id, &id);
                }
            });
            split(ui);
            ui.add_enabled_ui(has && idle, |ui| {
                if tool(ui, Glyph::Loop, "Rehearse", why("Bring random files back and compare them with the originals"), false).clicked() {
                    app.start(v, Task::Rehearse { point: None });
                }
                if tool(ui, Glyph::Tick, "Check", why("Read all stored data and compare checksums"), false).clicked() {
                    app.start(v, Task::Verify { point: None, full: true });
                }
                if v.copy.is_some() && w > 760.0 && tool(ui, Glyph::Copies, "Copy", why("Bring the second place up to date"), false).clicked() {
                    app.start(v, Task::Copy);
                }
            });
            split(ui);
            if tool(ui, Glyph::Pen, "Edit", "Change what, where and when", false).clicked() {
                app.editor = Some(Editor::open(&app.snap, v));
            }
            let more = tool(ui, Glyph::Dots, "More", "", false);
            let id = ui.id().with("job-more");
            if more.clicked() {
                ui.memory_mut(|m| m.toggle_popup(id));
            }
            egui::popup::popup_below_widget(ui, id, &more, egui::PopupCloseBehavior::CloseOnClick, |ui| {
                ui.set_min_width(250.0);
                job_menu(app, ui, v);
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if snap.jobs.len() > 1 {
                    ui.add_enabled_ui(snap.running().count() < snap.jobs.len(), |ui| {
                        if tool(ui, Glyph::PlayAll, "Back up all", "Back up every job that is switched on", false).clicked() {
                            app.back_up_all();
                        }
                    });
                }
                if tool(ui, Glyph::Plus, "New", "New backup job. Ctrl N", false).clicked() {
                    app.editor = Some(Editor::new(&app.snap));
                }
            });
        });
    });
}

/// Everything about a job that is not worth a button. Also the right-click menu.
pub fn job_menu(app: &mut App, ui: &mut Ui, v: &JobView) {
    let p = pal(ui);
    let w = &mut ui.style_mut().visuals.widgets;
    w.inactive.weak_bg_fill = egui::Color32::TRANSPARENT;
    w.inactive.bg_stroke = Stroke::NONE;
    let idle = v.running.is_none();
    let has = !v.state.points.is_empty();
    let entry = |ui: &mut Ui, on: bool, t: &str| {
        let hit = ui.add_enabled(on, egui::Button::new(txt(t, body(14.0), p.text)).min_size(vec2(234.0, 28.0))).clicked();
        if hit {
            ui.close_menu();
        }
        hit
    };
    ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
        if entry(ui, idle, "Back up now") {
            app.start(v, Task::Backup { full: false });
        }
        if entry(ui, idle, "Read everything again (full)") {
            app.start(v, Task::Backup { full: true });
        }
        if entry(ui, idle && has && v.copy.is_some(), "Copy to the second place") {
            app.start(v, Task::Copy);
        }
        ui.separator();
        if entry(ui, has, "Browse the newest backup") {
            super::files::open(app, &v.job.id, &v.state.points.last().unwrap().id);
        }
        if entry(ui, true, "Show its runs") {
            app.activity.clear_filter();
            app.activity.job = v.job.id.clone();
            app.go(Page::Activity);
        }
        ui.separator();
        if entry(ui, true, "Edit") {
            app.editor = Some(Editor::open(&app.snap, v));
        }
        if entry(ui, true, if v.job.enabled { "Switch off" } else { "Switch on" }) {
            let mut job = v.job.clone();
            job.enabled = !job.enabled;
            app.edit(Edit::SaveJob { job, password: None, new_place: None }, |_| {});
        }
    });
}
