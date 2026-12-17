//! The design system: tokens first, then the handful of components every page is made of.
//! See docs/DESIGN.md. Pages use these and never name a colour or size of their own.

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Painter, Pos2, Rect, Response, RichText, Sense,
    Shape, Stroke, StrokeKind, TextStyle, Ui, Vec2,
};
use lifeboat_engine::health::HealthLevel;

// ------------------------------------------------------------------ tokens

/// Every colour the app uses, by role. Pages ask for `p.warn` or `p.sub`, never for a
/// hex value, so light and dark mode stay in step and a colour changes in one place.
#[derive(Clone, Copy)]
pub struct Palette {
    /// Window ground, grouped surface, control, control under the pointer, text field.
    pub bg: Color32,
    /// The side menu, a step away from the ground.
    pub menu: Color32,
    /// The chosen entry in it.
    pub menu_on: Color32,
    pub surface: Color32,
    pub raised: Color32,
    pub lifted: Color32,
    pub field: Color32,
    pub text: Color32,
    pub sub: Color32,
    pub faint: Color32,
    pub line: Color32,
    /// Safe, now, and the thing to press.
    pub accent: Color32,
    pub on_accent: Color32,
    /// Needs a look.
    pub warn: Color32,
    /// Not safe.
    pub bad: Color32,
    /// One per job, so a job is recognised everywhere by its colour.
    pub hues: [Color32; 6],
}

/// A colour from 0xRRGGBB.
const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

// The dark palette: deep graphite, with teal as the one accent colour.
const DARK: Palette = Palette {
    bg: rgb(0x1a1b1e),
    menu: rgb(0x202124),
    menu_on: rgb(0x34363b),
    surface: rgb(0x25262a),
    raised: rgb(0x34363b),
    lifted: rgb(0x43454c),
    field: rgb(0x1b1c1f),
    text: rgb(0xf4f5f7),
    sub: rgb(0xb0b3bb),
    faint: rgb(0x8b8e97),
    line: rgb(0x36383d),
    accent: rgb(0x45d4b4),
    on_accent: rgb(0x06261e),
    warn: rgb(0xffc94d),
    bad: rgb(0xff6f66),
    hues: [rgb(0x6aa8ff), rgb(0xb596ff), rgb(0xff8ab8), rgb(0x5ccbea), rgb(0x9cd67a), rgb(0x8f98ff)],
};

// The light palette: the same roles on a cool light grey ground.
const LIGHT: Palette = Palette {
    bg: rgb(0xf1f2f5),
    menu: rgb(0xe6e8ec),
    menu_on: rgb(0xffffff),
    surface: rgb(0xffffff),
    raised: rgb(0xe7e8ec),
    lifted: rgb(0xd9dbe1),
    field: rgb(0xf4f5f7),
    text: rgb(0x1b1c1f),
    sub: rgb(0x55585f),
    faint: rgb(0x6d7079),
    line: rgb(0xe1e3e8),
    accent: rgb(0x087a63),
    on_accent: rgb(0xffffff),
    warn: rgb(0x966000),
    bad: rgb(0xc4342b),
    hues: [rgb(0x2f74d8), rgb(0x7a54d6), rgb(0xc93f7c), rgb(0x1586a8), rgb(0x4b8a24), rgb(0x4d58cf)],
};

// Corner radius of cards and dialogs, and of controls; the height of a control.
pub const RADIUS: u8 = 14;
const CONTROL_RADIUS: u8 = 9;
const CONTROL_H: f32 = 32.0;

/// The palette for the current light or dark mode.
pub fn pal(ui: &Ui) -> Palette {
    palette(ui.visuals().dark_mode)
}

/// The light or the dark palette.
pub fn palette(dark: bool) -> Palette {
    if dark {
        DARK
    } else {
        LIGHT
    }
}

impl Palette {
    /// The colour that stands for a health level: teal, grey, amber or red.
    pub fn level(&self, l: HealthLevel) -> Color32 {
        match l {
            HealthLevel::Ok => self.accent,
            HealthLevel::Unknown => self.faint,
            HealthLevel::Warning => self.warn,
            HealthLevel::Critical => self.bad,
        }
    }
    /// A job's colour, stable across restarts and renames.
    pub fn hue(&self, id: &str) -> Color32 {
        let n = id.bytes().fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize));
        self.hues[n % self.hues.len()]
    }
}

/// How worrying a run's result is.
pub fn status_level(s: &str) -> HealthLevel {
    match s {
        "Success" | "ok" => HealthLevel::Ok,
        "Warning" | "Stopped" | "Interrupted" => HealthLevel::Warning,
        "Failed" | "failed" => HealthLevel::Critical,
        _ => HealthLevel::Unknown,
    }
}

/// A colour made see-through.
pub fn fade(c: Color32, a: f32) -> Color32 {
    c.gamma_multiply(a)
}

/// Inter SemiBold, for labels and buttons.
pub fn semi(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}
/// Inter Display, for big numbers and page titles.
pub fn display(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("display".into()))
}
/// Inter Regular, for everything else.
pub fn body(size: f32) -> FontId {
    FontId::proportional(size)
}

/// Loads the fonts and sets the look of every egui widget once, at start.
pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut load = |name: &str, path: &str| -> bool {
        std::fs::read(path).map(|b| fonts.font_data.insert(name.into(), FontData::from_owned(b).into())).is_ok()
    };
    // Lifeboat is drawn in Inter. Linux has it as a system package; the Windows
    // installer puts it next to Lifeboat.exe. Without it, egui's own font is used.
    let beside = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("fonts/")));
    let inter = match beside.filter(|d| d.join("Inter-Regular.otf").is_file()) {
        Some(d) => d.to_string_lossy().into_owned(),
        None => "/usr/share/fonts/opentype/inter/".into(),
    };
    let regular = load("Inter", &format!("{inter}Inter-Regular.otf")) || load("Inter", "C:/Windows/Fonts/segoeui.ttf");
    let semibold = load("InterSemi", &format!("{inter}Inter-SemiBold.otf")) || load("InterSemi", "C:/Windows/Fonts/seguisb.ttf");
    let disp = load("InterDisplay", &format!("{inter}InterDisplay-SemiBold.otf"));
    let mono = load("Mono", "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf") || load("Mono", "C:/Windows/Fonts/consola.ttf");
    if regular {
        fonts.families.get_mut(&FontFamily::Proportional).unwrap().insert(0, "Inter".into());
    }
    if mono {
        fonts.families.get_mut(&FontFamily::Monospace).unwrap().insert(0, "Mono".into());
    }
    let base = fonts.families[&FontFamily::Proportional].clone();
    let with = |first: &[(&str, bool)]| first.iter().filter(|f| f.1).map(|f| f.0.to_string()).chain(base.iter().cloned()).collect::<Vec<_>>();
    fonts.families.insert(FontFamily::Name("semibold".into()), with(&[("InterSemi", semibold)]));
    fonts.families.insert(FontFamily::Name("display".into()), with(&[("InterDisplay", disp), ("InterSemi", semibold)]));
    ctx.set_fonts(fonts);
    for dark in [true, false] {
        ctx.style_mut_of(if dark { egui::Theme::Dark } else { egui::Theme::Light }, |s| style(s, dark));
    }
}

/// egui's own widgets, dressed in the palette.
fn style(s: &mut egui::Style, dark: bool) {
    let p = palette(dark);
    s.text_styles = [
        (TextStyle::Small, body(12.0)),
        (TextStyle::Body, body(14.0)),
        (TextStyle::Button, body(14.0)),
        (TextStyle::Heading, semi(16.0)),
        (TextStyle::Monospace, FontId::monospace(12.5)),
    ]
    .into();
    s.spacing.item_spacing = vec2(8.0, 8.0);
    s.spacing.button_padding = vec2(12.0, 6.0);
    s.spacing.interact_size = vec2(28.0, CONTROL_H);
    s.spacing.menu_margin = Margin::same(6);
    s.spacing.window_margin = Margin::same(22);
    s.spacing.combo_width = 180.0;
    s.spacing.scroll = egui::style::ScrollStyle { bar_outer_margin: -14.0, ..egui::style::ScrollStyle::floating() };
    s.interaction.selectable_labels = false;
    let v = &mut s.visuals;
    v.dark_mode = dark;
    v.panel_fill = p.bg;
    v.window_fill = p.surface;
    v.extreme_bg_color = p.field;
    v.faint_bg_color = p.surface;
    v.code_bg_color = p.field;
    v.override_text_color = None;
    v.hyperlink_color = p.accent;
    v.selection.bg_fill = fade(p.accent, 0.35);
    v.selection.stroke = Stroke::new(1.0_f32, p.text);
    v.window_corner_radius = CornerRadius::same(18);
    v.menu_corner_radius = CornerRadius::same(12);
    v.window_stroke = Stroke::new(1.0_f32, p.line);
    v.window_shadow = egui::Shadow { offset: [0, 16], blur: 48, spread: 0, color: Color32::from_black_alpha(if dark { 150 } else { 50 }) };
    v.popup_shadow = egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(if dark { 120 } else { 40 }) };
    let r = CornerRadius::same(CONTROL_RADIUS);
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = r;
        w.fg_stroke = Stroke::new(1.0_f32, p.text);
        w.bg_stroke = Stroke::NONE;
        w.expansion = 0.0;
        (w.bg_fill, w.weak_bg_fill) = (p.raised, p.raised);
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.line);
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.line);
    for w in [&mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        (w.bg_fill, w.weak_bg_fill) = (p.lifted, p.lifted);
    }
}

// ------------------------------------------------------------------ text

/// Text in a given font and colour.
pub fn txt(s: impl Into<String>, font: FontId, color: Color32) -> RichText {
    RichText::new(s).font(font).color(color)
}
/// A quiet line of explanation.
pub fn note(ui: &mut Ui, s: impl Into<String>) -> Response {
    let c = pal(ui).sub;
    ui.add(egui::Label::new(txt(s, body(13.0), c)).wrap())
}
/// A line that stands out.
pub fn strong(ui: &mut Ui, s: impl Into<String>) -> Response {
    let c = pal(ui).text;
    ui.add(egui::Label::new(txt(s, semi(14.0), c)).wrap())
}
/// A section title.
pub fn heading(ui: &mut Ui, s: impl Into<String>) -> Response {
    let c = pal(ui).text;
    ui.label(txt(s, semi(16.0), c))
}

/// A heading above a group.
pub fn group_title(ui: &mut Ui, s: &str) {
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        heading(ui, s);
    });
}

// ------------------------------------------------------------------ containers

/// The inset grouped surface everything sits on.
pub fn group<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = pal(ui);
    egui::Frame::new()
        .fill(p.surface)
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(Margin::symmetric(18, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// A thin dividing line across the available width.
pub fn hairline(ui: &mut Ui) {
    let p = pal(ui);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 9.0), Sense::hover());
    ui.painter().hline(r.x_range(), r.center().y, Stroke::new(1.0_f32, p.line));
}

/// A settings row: what it is on the left, its control on the right, both centred.
pub fn row(ui: &mut Ui, title: &str, text: &str, control: impl FnOnce(&mut Ui)) {
    let p = pal(ui);
    let w = ui.available_width();
    let tw = (w - 350.0).max(w * 0.45);
    let color = |c: Color32| if ui.is_enabled() { c } else { fade(c, 0.5) };
    let a = ui.painter().layout(title.into(), body(14.0), color(p.text), tw);
    let b = ui.painter().layout(text.into(), body(13.0), color(p.sub), tw);
    let h = a.size().y + if text.is_empty() { 0.0 } else { b.size().y + 2.0 };
    let (r, _) = ui.allocate_exact_size(vec2(w, h.max(CONTROL_H) + 4.0), Sense::hover());
    let top = r.center().y - h / 2.0;
    let below = top + a.size().y + 2.0;
    ui.painter().galley(pos2(r.left(), top), a, p.text);
    if !text.is_empty() {
        ui.painter().galley(pos2(r.left(), below), b, p.sub);
    }
    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::right_to_left(egui::Align::Center)), control);
}

/// The centred invitation of an empty page.
pub fn empty(ui: &mut Ui, title: &str, text: &str, action: Option<&str>) -> bool {
    let mut hit = false;
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.26).min(150.0));
        logo(ui, 54.0);
        ui.add_space(6.0);
        let p = pal(ui);
        ui.label(txt(title, display(20.0), p.text));
        ui.scope(|ui| {
            ui.set_max_width(420.0);
            ui.add(egui::Label::new(txt(text, body(14.0), p.sub)).wrap());
        });
        ui.add_space(6.0);
        hit = action.is_some_and(|a| button(ui, a, Kind::Primary).clicked());
    });
    hit
}

// ------------------------------------------------------------------ controls

/// How much a button stands out: one Primary per view, at most.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The one thing to do here. At most one per view.
    Primary,
    Normal,
    /// Accent text on nothing: secondary actions inside a group.
    Quiet,
    /// Deletes or overwrites something.
    Danger,
}

/// The app's button.
pub fn button(ui: &mut Ui, text: &str, kind: Kind) -> Response {
    let p = pal(ui);
    let pad = if kind == Kind::Quiet { 8.0 } else { 14.0 };
    let font = if kind == Kind::Primary || kind == Kind::Danger { semi(14.0) } else { body(14.0) };
    let g = ui.painter().layout_no_wrap(text.to_string(), font, Color32::PLACEHOLDER);
    let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + pad * 2.0, CONTROL_H), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), text));
    let hot = resp.hovered() || resp.is_pointer_button_down_on();
    let (fill, fg) = match kind {
        Kind::Primary => (if hot { p.accent.lerp_to_gamma(p.text, 0.18) } else { p.accent }, p.on_accent),
        Kind::Danger => (if hot { fade(p.bad, 0.32) } else { fade(p.bad, 0.2) }, p.bad),
        Kind::Normal => (if hot { p.lifted } else { p.raised }, p.text),
        Kind::Quiet => (if hot { p.raised } else { Color32::TRANSPARENT }, p.accent),
    };
    ui.painter().rect_filled(r, CornerRadius::same(CONTROL_RADIUS), fill);
    ui.painter().galley(r.center() - g.size() / 2.0, g, fg);
    focus_ring(ui, &resp, r, CONTROL_RADIUS);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Draws the ring that shows which control the keyboard is on.
pub fn focus_ring(ui: &Ui, resp: &Response, r: Rect, radius: u8) {
    if resp.has_focus() {
        ui.painter().rect_stroke(r.expand(2.0), CornerRadius::same(radius + 2), Stroke::new(2.0_f32, pal(ui).accent), StrokeKind::Outside);
    }
}

/// An iOS-style switch.
pub fn switch(ui: &mut Ui, on: &mut bool) -> Response {
    let p = pal(ui);
    let (r, mut resp) = ui.allocate_exact_size(vec2(44.0, 26.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *on, ""));
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    ui.painter().rect_filled(r, CornerRadius::same(13), p.lifted.lerp_to_gamma(p.accent, t));
    ui.painter().circle_filled(pos2(egui::lerp(r.left() + 13.0..=r.right() - 13.0, t), r.center().y), 10.5, Color32::WHITE);
    focus_ring(ui, &resp, r, 13);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A setting with a title, a line of explanation and a switch. True when it was flipped.
pub fn switch_row(ui: &mut Ui, title: &str, text: &str, on: &mut bool) -> bool {
    let mut changed = false;
    row(ui, title, text, |ui| changed = switch(ui, on).changed());
    changed
}

/// A segmented control.
pub fn segments<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, items: &[(T, &str)]) -> bool {
    let p = pal(ui);
    let mut changed = false;
    let galleys: Vec<_> = items.iter().map(|(_, t)| ui.painter().layout_no_wrap(t.to_string(), body(13.5), Color32::PLACEHOLDER)).collect();
    let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + 26.0).collect();
    let (r, _) = ui.allocate_exact_size(vec2(widths.iter().sum::<f32>() + 6.0, CONTROL_H), Sense::hover());
    ui.painter().rect_filled(r, CornerRadius::same(10), p.raised);
    let mut x = r.left() + 3.0;
    let id = ui.next_auto_id();
    ui.skip_ahead_auto_ids(1);
    for (i, ((v, name), g)) in items.iter().zip(galleys).enumerate() {
        let c = Rect::from_min_size(pos2(x, r.top() + 3.0), vec2(widths[i], r.height() - 6.0));
        x += widths[i];
        let resp = ui.interact(c, id.with(i), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let on = value == v;
        resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, ui.is_enabled(), on, *name));
        if on {
            let f = if ui.visuals().dark_mode { fade(p.faint, 0.55) } else { p.surface };
            ui.painter().rect_filled(c, CornerRadius::same(8), f);
        }
        focus_ring(ui, &resp, c, 7);
        ui.painter().galley(c.center() - g.size() / 2.0, g, if on || resp.hovered() { p.text } else { p.sub });
        if resp.clicked() && !on {
            *value = *v;
            changed = true;
        }
    }
    changed
}

/// A text field.
pub fn field(ui: &mut Ui, s: &mut String, hint: &str, width: f32) -> Response {
    ui.add(edit(s, hint, width))
}
/// A password field: the text is hidden.
pub fn password(ui: &mut Ui, s: &mut String, hint: &str, width: f32) -> Response {
    ui.add(edit(s, hint, width).password(true))
}
/// The common look of text fields.
fn edit<'a>(s: &'a mut String, hint: &str, width: f32) -> egui::TextEdit<'a> {
    egui::TextEdit::singleline(s).hint_text(hint.to_string()).desired_width(width - 20.0).margin(Margin::symmetric(10, 7)).vertical_align(egui::Align::Center)
}

/// A number with its unit, e.g. "keep [14] days". Zero can read as a word.
pub fn number(ui: &mut Ui, n: &mut u32, range: std::ops::RangeInclusive<u32>, unit: &'static str, zero: &'static str) -> Response {
    ui.add(egui::DragValue::new(n).range(range).speed(0.15).custom_formatter(move |v, _| match v as u32 {
        0 if !zero.is_empty() => zero.to_string(),
        n if unit.is_empty() => n.to_string(),
        1 => format!("1 {}", unit.trim_end_matches('s')),
        n => format!("{n} {unit}"),
    }))
}

/// A tick box for lists (switches are for settings).
pub fn tick(ui: &mut Ui, r: Rect, id: egui::Id, on: bool) -> Response {
    let p = pal(ui);
    let resp = ui.interact(r.expand(6.0), id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let box_ = Rect::from_center_size(r.center(), Vec2::splat(18.0));
    if on {
        ui.painter().rect_filled(box_, CornerRadius::same(6), p.accent);
        check_mark(ui.painter(), box_.center(), 9.0, p.on_accent);
    } else {
        ui.painter().rect_stroke(box_, CornerRadius::same(6), Stroke::new(1.5_f32, if resp.hovered() { p.text } else { p.faint }), StrokeKind::Inside);
    }
    focus_ring(ui, &resp, box_, 6);
    resp
}

/// A thin bar filled to `frac`, for progress and disk space.
pub fn bar(ui: &mut Ui, frac: f32, color: Color32, width: f32) {
    let p = pal(ui);
    let (r, _) = ui.allocate_exact_size(vec2(width, 8.0), Sense::hover());
    ui.painter().rect_filled(r, CornerRadius::same(4), p.raised);
    if frac > 0.0 {
        let f = Rect::from_min_size(r.min, vec2((r.width() * frac.clamp(0.0, 1.0)).max(8.0), r.height()));
        ui.painter().rect_filled(f, CornerRadius::same(4), color);
    }
}

// ------------------------------------------------------------------ drawn marks

/// A tick, drawn rather than taken from a font so it looks the same everywhere.
pub fn check_mark(p: &Painter, c: Pos2, s: f32, col: Color32) {
    p.add(Shape::line(vec![c + vec2(-0.45, 0.02) * s, c + vec2(-0.12, 0.36) * s, c + vec2(0.48, -0.36) * s], Stroke::new(s * 0.2, col)));
}
/// A cross.
pub fn cross(p: &Painter, c: Pos2, s: f32, col: Color32) {
    let st = Stroke::new(s * 0.22, col);
    p.line_segment([c + vec2(-0.4, -0.4) * s, c + vec2(0.4, 0.4) * s], st);
    p.line_segment([c + vec2(-0.4, 0.4) * s, c + vec2(0.4, -0.4) * s], st);
}
/// A warning triangle with its exclamation mark.
pub fn triangle(p: &Painter, c: Pos2, s: f32, col: Color32) {
    let pts = vec![c + vec2(0.0, -0.5) * s, c + vec2(0.55, 0.42) * s, c + vec2(-0.55, 0.42) * s];
    p.add(Shape::convex_polygon(pts, fade(col, 0.25), Stroke::new((s * 0.12).max(1.2), col)));
    p.vline(c.x, c.y - s * 0.14..=c.y + s * 0.1, Stroke::new(s * 0.12, col));
    p.circle_filled(c + vec2(0.0, 0.25) * s, s * 0.07, col);
}

/// Health as a shape and a colour, never colour alone.
pub fn level_mark(p: &Painter, c: Pos2, s: f32, l: HealthLevel, pal: &Palette) {
    let col = pal.level(l);
    match l {
        HealthLevel::Ok => {
            p.circle_filled(c, s * 0.5, fade(col, 0.22));
            check_mark(p, c, s * 0.52, col);
        }
        HealthLevel::Unknown => drop(p.circle_stroke(c, s * 0.42, Stroke::new((s * 0.1).max(1.2), col))),
        HealthLevel::Warning => triangle(p, c, s * 0.82, col),
        HealthLevel::Critical => {
            p.circle_filled(c, s * 0.5, fade(col, 0.25));
            cross(p, c, s * 0.5, col);
        }
    }
}

/// The icon for a health level, in its colour.
pub fn level_icon(ui: &mut Ui, l: HealthLevel, size: f32) {
    let p = pal(ui);
    let (r, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    level_mark(ui.painter(), r.center(), size, l, &p);
}

/// The app's icons. All are drawn with lines, so they stay sharp at any size and
/// need no icon font or image files.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    Folder,
    Disk,
    Computer,
    Usb,
    Network,
    File,
    Link,
    Clock,
    List,
    Pulse,
    Sliders,
    Search,
    Play,
    PlayAll,
    Stop,
    Back,
    Loop,
    Tick,
    Copies,
    Pen,
    Dots,
    Plus,
}

/// Draws an icon into `r`.
pub fn glyph(p: &Painter, r: Rect, g: Glyph, col: Color32) {
    let s = r.width();
    let at = |x: f32, y: f32| r.min + vec2(x, y) * s;
    let st = Stroke::new((s * 0.09).max(1.2), col);
    let rr = |a: Pos2, b: Pos2, rad: f32| p.rect_stroke(Rect::from_min_max(a, b), CornerRadius::same((s * rad) as u8), st, StrokeKind::Middle);
    match g {
        Glyph::Folder => {
            p.rect_filled(Rect::from_min_max(at(0.06, 0.16), at(0.5, 0.5)), CornerRadius::same((s * 0.1) as u8), col);
            p.rect_filled(Rect::from_min_max(at(0.06, 0.28), at(0.94, 0.84)), CornerRadius::same((s * 0.12) as u8), col);
        }
        Glyph::Disk => {
            rr(at(0.08, 0.22), at(0.92, 0.78), 0.14);
            p.circle_filled(at(0.73, 0.6), s * 0.07, col);
            p.hline(at(0.22, 0.0).x..=at(0.5, 0.0).x, at(0.0, 0.6).y, st);
        }
        Glyph::Computer => {
            rr(at(0.1, 0.14), at(0.9, 0.68), 0.1);
            p.hline(at(0.28, 0.0).x..=at(0.72, 0.0).x, at(0.0, 0.88).y, st);
        }
        Glyph::Usb => {
            rr(at(0.26, 0.36), at(0.74, 0.94), 0.12);
            rr(at(0.36, 0.08), at(0.64, 0.36), 0.03);
        }
        Glyph::Network => {
            rr(at(0.1, 0.12), at(0.9, 0.44), 0.08);
            rr(at(0.1, 0.56), at(0.9, 0.88), 0.08);
            p.circle_filled(at(0.27, 0.28), s * 0.06, col);
            p.circle_filled(at(0.27, 0.72), s * 0.06, col);
        }
        Glyph::File => {
            p.add(Shape::closed_line(vec![at(0.2, 0.06), at(0.58, 0.06), at(0.82, 0.3), at(0.82, 0.94), at(0.2, 0.94)], st));
        }
        Glyph::Clock => {
            p.circle_stroke(at(0.5, 0.5), s * 0.42, st);
            p.add(Shape::line(vec![at(0.5, 0.24), at(0.5, 0.52), at(0.68, 0.62)], st));
        }
        Glyph::List => {
            for y in [0.2, 0.5, 0.8] {
                p.circle_filled(at(0.12, y), s * 0.07, col);
                p.hline(at(0.32, 0.0).x..=at(0.94, 0.0).x, at(0.0, y).y, st);
            }
        }
        Glyph::Pulse => {
            p.add(Shape::line(vec![at(0.04, 0.54), at(0.26, 0.54), at(0.4, 0.16), at(0.6, 0.86), at(0.74, 0.54), at(0.96, 0.54)], st));
        }
        Glyph::Sliders => {
            for (y, k) in [(0.2, 0.68), (0.5, 0.3), (0.8, 0.58)] {
                p.hline(at(0.06, 0.0).x..=at(k - 0.12, 0.0).x, at(0.0, y).y, st);
                p.hline(at(k + 0.12, 0.0).x..=at(0.94, 0.0).x, at(0.0, y).y, st);
                p.circle_stroke(at(k, y), s * 0.1, st);
            }
        }
        Glyph::Search => {
            p.circle_stroke(at(0.42, 0.42), s * 0.32, st);
            p.line_segment([at(0.66, 0.66), at(0.94, 0.94)], st);
        }
        Glyph::Play => {
            p.add(Shape::convex_polygon(vec![at(0.24, 0.1), at(0.9, 0.5), at(0.24, 0.9)], col, Stroke::NONE));
        }
        Glyph::PlayAll => {
            p.add(Shape::convex_polygon(vec![at(0.04, 0.16), at(0.5, 0.5), at(0.04, 0.84)], col, Stroke::NONE));
            p.add(Shape::convex_polygon(vec![at(0.5, 0.16), at(0.96, 0.5), at(0.5, 0.84)], col, Stroke::NONE));
        }
        Glyph::Stop => {
            p.rect_filled(Rect::from_min_max(at(0.18, 0.18), at(0.82, 0.82)), CornerRadius::same((s * 0.12) as u8), col);
        }
        Glyph::Back => {
            // an arrow turning back
            let arc = |i: i32| at(0.54, 0.54) + Vec2::angled(-2.4 + i as f32 * 0.32) * s * 0.36;
            p.add(Shape::line((0..=15).map(arc).collect(), st));
            p.add(Shape::convex_polygon(vec![at(0.04, 0.12), at(0.46, 0.2), at(0.14, 0.5)], col, Stroke::NONE));
        }
        Glyph::Loop => {
            for half in [0.0, std::f32::consts::PI] {
                let dir = |a: f32| Vec2::angled(a + half) * s;
                let c = at(0.5, 0.5);
                p.add(Shape::line((0..=8).map(|i| c + dir(0.35 + i as f32 * 0.27) * 0.38).collect(), st));
                p.add(Shape::convex_polygon(vec![c + dir(2.95) * 0.4, c + dir(2.45) * 0.2, c + dir(2.4) * 0.58], col, Stroke::NONE));
            }
        }
        Glyph::Tick => {
            p.circle_stroke(at(0.5, 0.5), s * 0.43, st);
            p.add(Shape::line(vec![at(0.3, 0.52), at(0.45, 0.67), at(0.72, 0.36)], st));
        }
        Glyph::Copies => {
            rr(at(0.08, 0.08), at(0.66, 0.66), 0.12);
            p.add(Shape::line(vec![at(0.84, 0.34), at(0.92, 0.4), at(0.92, 0.84), at(0.84, 0.92), at(0.4, 0.92), at(0.34, 0.84)], st));
        }
        Glyph::Pen => {
            p.add(Shape::closed_line(vec![at(0.1, 0.9), at(0.16, 0.64), at(0.7, 0.1), at(0.9, 0.3), at(0.36, 0.84)], st));
        }
        Glyph::Dots => {
            for x in [0.16, 0.5, 0.84] {
                p.circle_filled(at(x, 0.5), s * 0.1, col);
            }
        }
        Glyph::Plus => {
            p.hline(at(0.1, 0.0).x..=at(0.9, 0.0).x, at(0.0, 0.5).y, st);
            p.vline(at(0.5, 0.0).x, at(0.0, 0.1).y..=at(0.0, 0.9).y, st);
        }
        Glyph::Link => {
            p.line_segment([at(0.2, 0.8), at(0.78, 0.22)], st);
            p.add(Shape::line(vec![at(0.38, 0.2), at(0.8, 0.2), at(0.8, 0.62)], st));
        }
    }
}

/// An icon on a rounded coloured tile, like a job's icon.
pub fn paint_tile(p: &Painter, r: Rect, g: Glyph, hue: Color32, ink: Color32) {
    p.rect_filled(r, CornerRadius::same((r.width() * 0.27) as u8), hue);
    glyph(p, r.shrink(r.width() * 0.24), g, ink);
}

/// The coloured rounded square that stands for a job or place.
pub fn tile(ui: &mut Ui, g: Glyph, hue: Color32, size: f32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    paint_tile(ui.painter(), r, g, hue, pal(ui).bg);
}

/// The lifebuoy.
pub fn logo(ui: &mut Ui, size: f32) {
    let p = pal(ui);
    let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let (c, mid, w) = (r.center(), size * 0.34, size * 0.22);
    ui.painter().circle_stroke(c, mid, Stroke::new(w, p.text));
    for q in 0..4 {
        let a0 = (q as f32 + 0.5) * std::f32::consts::FRAC_PI_2 - 0.4;
        let pts = (0..=10).map(|i| c + Vec2::angled(a0 + 0.08 * i as f32) * mid).collect();
        ui.painter().add(Shape::line(pts, Stroke::new(w + 1.0, p.accent)));
    }
}

/// Text placed by hand, for charts and the timeline. Returns where it landed.
pub fn text_at(p: &Painter, at: Pos2, a: Align2, s: impl ToString, f: FontId, c: Color32) -> Rect {
    p.text(at, a, s, f, c)
}

/// One line of text cut with an ellipsis to fit `width`.
pub fn clipped(p: &Painter, at: Pos2, s: &str, f: FontId, c: Color32, width: f32) {
    let mut job = egui::text::LayoutJob::simple_singleline(s.to_string(), f, c);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(10.0));
    let g = p.layout_job(job);
    p.galley(at - vec2(0.0, g.size().y / 2.0), g, c);
}
