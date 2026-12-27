//! Native drawing and shared mobile controls for the preview.
use super::{ProjectInfo, ProjectKind, Tab};
use eframe::egui::{self, *};

pub const BG: Color32 = Color32::from_rgb(15, 17, 22);
pub const PANEL: Color32 = Color32::from_rgb(26, 29, 36);
pub const EDGE: Color32 = Color32::from_rgb(47, 51, 61);
pub const TEXT: Color32 = Color32::from_rgb(245, 245, 248);
pub const MUTED: Color32 = Color32::from_rgb(162, 169, 185);
pub const ORANGE: Color32 = Color32::from_rgb(255, 147, 85);
pub const GREEN: Color32 = Color32::from_rgb(101, 220, 177);
pub const LILAC: Color32 = Color32::from_rgb(183, 168, 255);
const BUTTON: Color32 = Color32::from_rgb(39, 43, 54);

pub fn fonts(ctx: &Context) {
    let mut defs = FontDefinitions::default();
    let family = FontFamily::Proportional;
    let mut bold = defs.families[&family].clone();
    for (name, list) in [
        ("Roboto-Regular", defs.families.get_mut(&family).unwrap()),
        ("SourceSansPro-Bold", &mut bold),
    ] {
        if let Ok(bytes) = std::fs::read(format!("/system/fonts/{name}.ttf")) {
            defs.font_data
                .insert(name.into(), FontData::from_owned(bytes).into());
            list.insert(0, name.into());
        }
    }
    defs.families.insert(FontFamily::Name("Title".into()), bold);
    ctx.set_fonts(defs);
}

pub fn title(n: f32) -> FontId {
    FontId::new(n, FontFamily::Name("Title".into()))
}
pub fn style(ui: &mut Ui) {
    let s = ui.style_mut();
    s.text_styles.insert(TextStyle::Heading, title(22.));
    s.text_styles
        .insert(TextStyle::Body, FontId::proportional(14.));
    s.text_styles.insert(TextStyle::Button, title(14.));
    s.text_styles
        .insert(TextStyle::Small, FontId::proportional(12.));
    s.text_styles
        .insert(TextStyle::Monospace, FontId::monospace(13.));
    s.spacing.interact_size.y = 40.;
    s.spacing.item_spacing = vec2(8., 9.);
    s.spacing.button_padding = vec2(12., 9.);
    s.spacing.text_edit_width = 180.;
    let v = &mut s.visuals;
    *v = Visuals::dark();
    v.panel_fill = BG;
    v.faint_bg_color = PANEL;
    v.extreme_bg_color = BG;
    v.selection.bg_fill = Color32::from_rgb(91, 57, 41);
    v.selection.stroke = Stroke::new(1., ORANGE);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1., TEXT);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1., EDGE);
    for (st, fill, border) in [
        (&mut v.widgets.inactive, BUTTON, EDGE),
        (
            &mut v.widgets.hovered,
            Color32::from_rgb(50, 54, 66),
            ORANGE,
        ),
        (&mut v.widgets.active, Color32::from_rgb(70, 49, 42), ORANGE),
        (&mut v.widgets.open, BUTTON, EDGE),
    ] {
        st.corner_radius = 10.into();
        st.bg_fill = fill;
        st.weak_bg_fill = fill;
        st.bg_stroke = Stroke::new(1., border);
        st.fg_stroke = Stroke::new(1.5, TEXT);
        st.expansion = 0.;
    }
}

pub fn card() -> Frame {
    Frame::new()
        .fill(PANEL)
        .corner_radius(16)
        .inner_margin(14)
        .stroke(Stroke::new(1., EDGE))
}
pub fn hint(ui: &mut Ui, msg: impl Into<String>) {
    ui.label(RichText::new(msg).color(MUTED).size(13.));
}
pub fn action(ui: &mut Ui, text: &str, primary: bool) -> Response {
    let b =
        Button::new(
            RichText::new(text)
                .font(title(14.))
                .color(if primary { BG } else { TEXT }),
        )
        .fill(if primary { ORANGE } else { BUTTON })
        .corner_radius(11)
        .stroke(Stroke::NONE);
    let response = ui.add_sized([ui.available_width(), 45.], b);
    follow_tab(ui, &response);
    response
}
pub(super) fn follow_tab(ui: &Ui, response: &Response) {
    if response.gained_focus() && ui.input(|i| i.key_pressed(Key::Tab)) {
        response.scroll_to_me(None);
    }
}
pub fn section(ui: &mut Ui, name: &str) {
    ui.label(RichText::new(name).font(title(18.)).color(TEXT));
}
pub fn badge(p: &Painter, pos: Pos2, caption: &str, fg: Color32, fill: Color32) {
    let g = p.layout_no_wrap(caption.into(), title(11.), fg);
    let rect = Rect::from_center_size(pos, g.size() + vec2(16., 9.));
    p.rect_filled(rect, 9, fill);
    p.galley(rect.min + vec2(8., 4.5), g, fg);
}
fn line(p: &Painter, points: &[Pos2], color: Color32, thickness: f32) {
    p.add(Shape::line(points.to_vec(), Stroke::new(thickness, color)));
}
fn face(p: &Painter, arr: [Pos2; 4], fill: Color32) {
    p.add(Shape::convex_polygon(arr.to_vec(), fill, Stroke::NONE));
}
fn layers(p: &Painter, c: Pos2, k: f32) {
    let at = |x: f32, y: f32| c + vec2(x, y) * k;
    for (y, t, l, r) in [
        (
            11.,
            Color32::from_rgb(118, 59, 38),
            Color32::from_rgb(218, 83, 32),
            Color32::from_rgb(145, 58, 31),
        ),
        (
            1.,
            Color32::from_rgb(209, 85, 35),
            Color32::from_rgb(252, 120, 45),
            Color32::from_rgb(194, 69, 29),
        ),
        (
            -9.,
            Color32::from_rgb(255, 183, 110),
            ORANGE,
            Color32::from_rgb(245, 104, 38),
        ),
    ] {
        let (a, b, d, e) = (at(-19., y), at(0., y - 9.), at(19., y), at(0., y + 9.));
        face(p, [a, e, at(0., y + 14.), at(-19., y + 5.)], l);
        face(p, [e, d, at(19., y + 5.), at(0., y + 14.)], r);
        face(p, [a, b, d, e], t);
    }
}

fn icon(p: &Painter, c: Pos2, tab: Tab, color: Color32) {
    let pt = |x: f32, y: f32| c + vec2(x, y);
    let s = Stroke::new(1.65, color);
    let path = |ps: &[(f32, f32)]| {
        line(
            p,
            &ps.iter().map(|&(x, y)| pt(x, y)).collect::<Vec<_>>(),
            color,
            1.65,
        )
    };
    match tab {
        Tab::Projects => {
            path(&[
                (-9., 7.),
                (-9., -7.),
                (-2., -7.),
                (0., -4.),
                (9., -4.),
                (9., 7.),
                (-9., 7.),
            ]);
            path(&[(-8., -1.), (9., -1.)]);
        }
        Tab::Editor => {
            path(&[(-5., -5.), (-10., 0.), (-5., 5.)]);
            path(&[(5., -5.), (10., 0.), (5., 5.)]);
            path(&[(2., -8.), (-2., 8.)]);
        }
        Tab::History => {
            p.circle_stroke(c, 8., s);
            path(&[(0., -5.), (0., 0.), (4., 2.)]);
        }
        Tab::Build => {
            path(&[
                (0., -9.),
                (8., -4.),
                (8., 5.),
                (0., 10.),
                (-8., 5.),
                (-8., -4.),
                (0., -9.),
            ]);
            path(&[(-8., -4.), (0., 1.), (8., -4.)]);
            path(&[(0., 1.), (0., 10.)]);
        }
        Tab::Agents => {
            p.rect_stroke(
                Rect::from_center_size(pt(0., 1.), vec2(18., 13.)),
                4,
                s,
                StrokeKind::Middle,
            );
            for x in [-3., 3.] {
                p.circle_filled(pt(x, 1.), 1.3, color);
            }
            path(&[(0., -6.), (0., -9.)]);
            p.circle_filled(pt(0., -9.), 1.6, color);
        }
        Tab::Linux => {
            p.rect_stroke(
                Rect::from_center_size(c, vec2(19., 15.)),
                3,
                s,
                StrokeKind::Middle,
            );
            path(&[(-6., -3.), (-3., 0.), (-6., 3.)]);
            path(&[(0., 3.), (5., 3.)]);
        }
    }
}

pub fn header(ui: &mut Ui, rect: Rect) {
    let p = ui.painter();
    let c = rect.left_center();
    layers(p, c + vec2(29., -2.), 0.69);
    p.text(
        c + vec2(50., 0.),
        Align2::LEFT_CENTER,
        "APKForge",
        title(20.),
        TEXT,
    );
    badge(
        p,
        rect.right_center() - vec2(62., 0.),
        concat!("ARM64  ·  ", env!("CARGO_PKG_VERSION")),
        MUTED,
        BUTTON,
    );
}
pub fn navigation(ui: &mut Ui, rect: Rect, tab: &mut Tab) {
    ui.painter().rect_filled(rect, 0, PANEL);
    ui.painter()
        .hline(rect.x_range(), rect.top(), Stroke::new(1., EDGE));
    let w = rect.width() / 6.;
    for (i, (kind, name)) in [
        (Tab::Projects, "Проекты"),
        (Tab::Editor, "Код"),
        (Tab::Build, "Сборка"),
        (Tab::History, "История"),
        (Tab::Agents, "Агенты"),
        (Tab::Linux, "Linux"),
    ]
    .into_iter()
    .enumerate()
    {
        let r = Rect::from_min_size(rect.min + vec2(i as f32 * w, 0.), vec2(w, rect.height()));
        let response = ui.interact(r, ui.make_persistent_id(("tab", i)), Sense::click());
        if response.clicked() {
            *tab = kind;
        }
        let active = *tab == kind;
        let col = if active { ORANGE } else { MUTED };
        let p = ui.painter();
        let c = r.center_top() + vec2(0., 21.);
        if active || response.has_focus() {
            p.rect_filled(
                Rect::from_center_size(c, vec2(w.min(48.) - 3., 29.)),
                12,
                Color32::from_rgb(66, 43, 35),
            );
        }
        if response.has_focus() {
            p.hline(
                r.shrink(8.).x_range(),
                r.top() + 1.,
                Stroke::new(2., ORANGE),
            );
        }
        icon(p, c, kind, col);
        p.text(
            r.center_bottom() - vec2(0., 8.),
            Align2::CENTER_BOTTOM,
            name,
            FontId::proportional((w / 5.3).clamp(9., 12.)),
            col,
        );
    }
}
pub fn project_hero(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 82.), Sense::hover());
    let p = ui.painter_at(rect);
    let c = rect.right_center() - vec2(49., 4.);
    let grid = Color32::from_rgb(59, 47, 44);
    for i in -3..=3 {
        for sign in [-1., 1.] {
            let start = c + vec2(-70., i as f32 * 16. - sign * 35.);
            p.line_segment(
                [start, start + vec2(142., 71. * sign)],
                Stroke::new(0.7, grid),
            );
        }
    }
    for (dx, dy) in [(-50., -9.), (39., -17.), (-34., 27.), (43., 16.)] {
        let z = c + vec2(dx, dy);
        p.circle_filled(z, 1.7, ORANGE);
    }
    layers(&p, c, 1.6);
    let pt = |x: f32, y: f32| c + vec2(x, y);
    line(&p, &[pt(-6., -18.), pt(-13., -14.), pt(-6., -10.)], BG, 2.);
    line(&p, &[pt(6., -18.), pt(13., -14.), pt(6., -10.)], BG, 2.);
    line(&p, &[pt(3., -21.), pt(-3., -7.)], BG, 2.);
    let anchor = rect.left_center();
    let narrow = rect.width() < 262.;
    p.text(
        anchor - vec2(0., 12.),
        Align2::LEFT_CENTER,
        "Новый проект",
        title(if narrow { 17. } else { 21. }),
        TEXT,
    );
    p.text(
        anchor + vec2(0., 13.),
        Align2::LEFT_CENTER,
        "Выбери шаблон",
        FontId::proportional(13.),
        MUTED,
    );
}
pub fn project_row(ui: &mut Ui, project: &ProjectInfo) -> (bool, bool) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 70.), Sense::hover());
    let mut open = r;
    open.max.x -= 52.;
    let mut export = r;
    export.min.x = open.max.x;
    let pick = ui.interact(
        open,
        ui.make_persistent_id(("open", &project.id)),
        Sense::click(),
    );
    let download = ui.interact(
        export,
        ui.make_persistent_id(("zip", &project.id)),
        Sense::click(),
    );
    let p = ui.painter();
    p.rect_filled(
        r,
        14,
        if pick.is_pointer_button_down_on() {
            BUTTON
        } else {
            PANEL
        },
    );
    let html = project.kind == ProjectKind::Html;
    let c = open.left_center() + vec2(30., 0.);
    let color = if html { ORANGE } else { LILAC };
    p.rect_filled(
        Rect::from_center_size(c, vec2(38., 38.)),
        11,
        if html {
            Color32::from_rgb(64, 43, 35)
        } else {
            Color32::from_rgb(49, 42, 74)
        },
    );
    icon(p, c, if html { Tab::Editor } else { Tab::Build }, color);
    let mut job = egui::text::LayoutJob::simple_singleline(project.name.clone(), title(15.), TEXT);
    job.wrap = egui::text::TextWrapping::truncate_at_width((open.width() - 66.).max(20.));
    let title = p.layout_job(job);
    p.galley(c + vec2(30., -20.), title, TEXT);
    p.text(
        c + vec2(30., 11.),
        Align2::LEFT_CENTER,
        if project.legacy {
            "Архив · 1.8"
        } else if html {
            "HTML"
        } else {
            "Rust"
        },
        FontId::proportional(12.),
        MUTED,
    );
    let d = export.center();
    line(p, &[d + vec2(0., -15.), d + vec2(0., -3.)], MUTED, 1.5);
    line(
        p,
        &[d + vec2(-5., -8.), d + vec2(0., -3.), d + vec2(5., -8.)],
        MUTED,
        1.5,
    );
    p.text(
        d + vec2(0., 10.),
        Align2::CENTER_CENTER,
        "ZIP",
        FontId::monospace(11.),
        MUTED,
    );
    for resp in [&pick, &download] {
        if resp.has_focus() {
            p.rect_stroke(
                resp.rect.shrink(1.),
                12,
                Stroke::new(1., ORANGE),
                StrokeKind::Inside,
            );
        }
    }
    follow_tab(ui, &pick);
    follow_tab(ui, &download);
    (pick.clicked(), download.clicked())
}

pub fn highlight(ui: &Ui, source: &str, width: f32, html: bool) -> std::sync::Arc<Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = width;
    let font = FontId::monospace(13.);
    let mut append = |s: &str, color| job.append(s, 0., TextFormat::simple(font.clone(), color));
    // Keep very large files usable without a separate layout section per token.
    if source.len() > 32 * 1024 {
        append(source, TEXT);
    } else {
        let mut tag = false;
        let mut quote = false;
        let mut start = 0;
        let mut color = TEXT;
        for (i, ch) in source.char_indices() {
            let next = match ch {
                '"' => {
                    quote = !quote;
                    GREEN
                }
                _ if quote => GREEN,
                '<' if html => {
                    tag = true;
                    ORANGE
                }
                '>' if html => {
                    tag = false;
                    ORANGE
                }
                _ if tag => ORANGE,
                '{' | '}' | '[' | ']' | '(' | ')' | '=' | ';' if !html => LILAC,
                '0'..='9' if !html => ORANGE,
                _ => TEXT,
            };
            if next != color {
                append(&source[start..i], color);
                start = i;
                color = next;
            }
        }
        append(&source[start..], color);
    }
    ui.fonts_mut(|f| f.layout_job(job))
}
/// Brief feedback beside the navigation bar, even when a long page is scrolled.
/// The complete message is also kept at the end of the page.
#[derive(Default)]
pub struct Notice {
    message: String,
    until: f64,
    details: bool,
}

impl Notice {
    pub fn changed(&self, message: &str) -> bool {
        self.message != message
    }
    pub fn show_footer(&self, ui: &Ui, message: &str) -> bool {
        !message.is_empty()
            && !message.starts_with("Открыт проект «")
            && !self.changed(message)
            && !self.details
            && self.until <= ui.input(|i| i.time)
    }
    pub fn draw(&mut self, ui: &mut Ui, main: &mut Rect, message: &str) {
        let time = ui.input(|i| i.time);
        if self.changed(message) {
            self.message = message.to_owned();
            self.details = false;
            self.until = if message.is_empty() || message.starts_with("Открыт проект «")
            {
                0.
            } else {
                time + 5.5
            };
        }
        if self.details {
            let dialog = egui::Modal::new(Id::unique("status-details")).show(ui.ctx(), |ui| {
                ui.set_max_width((main.width() - 28.).max(150.));
                section(ui, "Сообщение");
                ScrollArea::vertical()
                    .max_height((main.height() - 105.).max(85.))
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(message).wrap().selectable(true));
                    });
                if action(ui, "Закрыть", true).clicked() {
                    ui.close();
                }
            });
            if dialog.should_close() {
                self.details = false;
                self.until = 0.;
            }
        }
        if self.until <= time || main.height() < 166. || main.width() < 130. {
            return;
        }
        let rect = Rect::from_min_max(pos2(main.left(), main.bottom() - 38.), main.max);
        main.max.y = rect.top() - 5.;
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64(
                (self.until - time).min(5.5),
            ));
        let tap = ui.interact(rect, Id::unique("status-bar"), Sense::CLICK);
        let p = ui.painter();
        p.rect_filled(rect, 12, Color32::from_rgb(42, 46, 57));
        p.circle_filled(pos2(rect.left() + 14., rect.center().y), 3.5, ORANGE);
        let first = message
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(150)
            .collect::<String>();
        let mut job = egui::text::LayoutJob::simple(
            first,
            FontId::proportional(13.),
            TEXT,
            rect.width() - 48.,
        );
        job.wrap.max_rows = 1;
        let text = p.layout_job(job);
        p.galley(
            pos2(rect.left() + 26., rect.center().y - text.size().y / 2.),
            text,
            TEXT,
        );
        p.text(
            pos2(rect.right() - 14., rect.center().y),
            Align2::CENTER_CENTER,
            "›",
            title(19.),
            MUTED,
        );
        if tap.clicked() {
            self.details = true;
            ui.ctx().request_repaint();
        }
    }
}
