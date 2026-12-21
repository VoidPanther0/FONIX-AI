// FONIX desktop - first onboarding screen, native Rust (egui + rodio).

use std::{f32::consts::TAU, io::Cursor, sync::Arc, time::Duration};

use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Id, Pos2,
    Rect, Sense, Stroke, Vec2,
};
use rodio::{Decoder, MixerDeviceSink, Player};

const BG: Color32 = Color32::from_rgb(2, 6, 10);
const INK: Color32 = Color32::from_rgb(242, 250, 253);
const TEXT: Color32 = Color32::from_rgb(182, 202, 213);
const DIM: Color32 = Color32::from_rgb(124, 148, 162);
const HOT: Color32 = Color32::from_rgb(232, 251, 255);
const GREEN: Color32 = Color32::from_rgb(69, 240, 168);

const MUSIC: &[u8] = include_bytes!("../assets/audio/onboarding-score.mp3");
const CLICK: &[u8] = include_bytes!("../assets/audio/ui_click.wav");
const HOVER: &[u8] = include_bytes!("../assets/audio/hover.wav");

fn accent(alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(95, 225, 255, (alpha.clamp(0.0, 1.0) * 255.0) as u8)
}

fn display(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("display".into()))
}

fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

fn sans(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

fn tracked(s: &str) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 {
            out.push('\u{2009}');
        }
        out.push(c);
    }
    out
}

fn setup(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let files: [(&str, &[u8]); 9] = [
        ("barlow-condensed-300", include_bytes!("../assets/fonts/barlow-condensed-latin-300-normal.ttf")),
        ("barlow-condensed-400", include_bytes!("../assets/fonts/barlow-condensed-latin-400-normal.ttf")),
        ("barlow-condensed-500", include_bytes!("../assets/fonts/barlow-condensed-latin-500-normal.ttf")),
        ("barlow-condensed-600", include_bytes!("../assets/fonts/barlow-condensed-latin-600-normal.ttf")),
        ("barlow-400", include_bytes!("../assets/fonts/barlow-latin-400-normal.ttf")),
        ("barlow-500", include_bytes!("../assets/fonts/barlow-latin-500-normal.ttf")),
        ("barlow-600", include_bytes!("../assets/fonts/barlow-latin-600-normal.ttf")),
        ("jetbrains-400", include_bytes!("../assets/fonts/jetbrains-mono-latin-400-normal.ttf")),
        ("jetbrains-500", include_bytes!("../assets/fonts/jetbrains-mono-latin-500-normal.ttf")),
    ];
    for (name, bytes) in files {
        fonts.font_data.insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
    }
    fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "barlow-400".into());
    fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "jetbrains-400".into());
    fonts.families.insert(
        FontFamily::Name("display".into()),
        vec!["barlow-condensed-400".into(), "barlow-condensed-500".into(), "barlow-condensed-300".into()],
    );
    ctx.set_fonts(fonts);

    ctx.all_styles_mut(|style| {
        style.visuals.panel_fill = BG;
        style.visuals.window_fill = BG;
        style.visuals.override_text_color = Some(TEXT);
        style.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, accent(0.18));
        style.visuals.widgets.inactive.bg_fill = accent(0.05);
        style.visuals.widgets.hovered.bg_fill = accent(0.14);
        style.visuals.widgets.active.bg_fill = accent(0.22);
        style.spacing.item_spacing = Vec2::new(0.0, 0.0);
        style.spacing.window_margin = egui::Margin::same(0);
    });
}

fn cpu_short(brand: &str) -> String {
    let cleaned = brand
        .replace("(R)", "")
        .replace("(TM)", "")
        .replace("CPU", "")
        .replace("Processor", "")
        .replace("  ", " ");
    let cleaned = cleaned.trim();
    let lower = cleaned.to_lowercase();
    if let Some(pos) = lower.find("ryzen") {
        let tail: Vec<&str> = cleaned[pos..].split_whitespace().collect();
        if tail.len() > 1 {
            return format!("Ryzen {}", tail[1]);
        }
    }
    if let Some(pos) = lower.find("core") {
        let tail: Vec<&str> = cleaned[pos..].split_whitespace().collect();
        if tail.len() > 1 {
            return format!("Core {}", tail[1]);
        }
    }
    if let Some(pos) = lower.find("ultra") {
        let tail: Vec<&str> = cleaned[pos..].split_whitespace().collect();
        if tail.len() > 1 {
            return format!("Ultra {}", tail[1]);
        }
    }
    cleaned.split_whitespace().take(2).collect::<Vec<_>>().join(" ")
}

fn machine_line() -> String {
    let Ok(mut sys) = sysinfo::System::new_all() else {
        return "A quiet machine.".to_string();
    };
    sys.refresh_memory();
    let ram = (sys.total_memory() as f64 / 1_000_000_000.0).round() as u32;
    let cpu = sys
        .cpus()
        .first()
        .map(|c| cpu_short(c.brand()))
        .unwrap_or_default();
    let lead = if ram >= 16 {
        "A strong machine."
    } else if ram >= 8 {
        "A good machine."
    } else {
        "A quiet machine."
    };
    let mut parts = Vec::new();
    if ram > 0 {
        parts.push(format!("{ram} GB"));
    }
    if !cpu.is_empty() {
        parts.push(cpu);
    }
    if parts.is_empty() {
        lead.to_string()
    } else {
        format!("{lead} {}.", parts.join(", "))
    }
}

fn greeting() -> String {
    let now = chrono::Local::now();
    use chrono::Timelike;
    let h = now.hour();
    let h12 = (h + 11) % 12 + 1;
    let time = format!("{h12}:{:02}", now.minute());
    let word = match h {
        5..=11 => "Good morning",
        12..=16 => "Good afternoon",
        17..=21 => "Good evening",
        _ => "Good evening",
    };
    format!("{word}. It's {time}.")
}

struct Audio {
    _stream: MixerDeviceSink,
    music: Player,
    sfx: Player,
}

impl Audio {
    fn new() -> Option<Self> {
        let stream = rodio::DeviceSinkBuilder::open_default_sink().ok()?;
        let music = Player::connect_new(stream.mixer());
        let sfx = Player::connect_new(stream.mixer());
        music.set_volume(0.30);
        sfx.set_volume(0.45);
        let source = Decoder::new_looped(Cursor::new(MUSIC)).ok()?;
        music.append(source);
        Some(Self { _stream: stream, music, sfx })
    }

    fn music_on(&self) -> bool {
        !self.music.is_paused()
    }

    fn toggle_music(&self) {
        if self.music.is_paused() {
            self.music.play();
        } else {
            self.music.pause();
        }
    }

    fn sfx(&self, bytes: &'static [u8]) {
        if let Ok(src) = Decoder::new(Cursor::new(bytes)) {
            self.sfx.append(src);
        }
    }
}

#[derive(Default)]
struct Hover {
    current: Option<&'static str>,
}

struct FonixApp {
    audio: Option<Audio>,
    particles: Vec<[f32; 3]>,
    dust: Vec<[f32; 3]>,
    machine: String,
    hover: Hover,
    signin_open: bool,
    email: String,
    signin_status: Option<String>,
}

impl FonixApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup(&cc.egui_ctx);
        let mut rng: u32 = 0x9E37_79B9;
        let mut rand = move || {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            (rng as f32) / (u32::MAX as f32)
        };
        let n = 1500;
        let ga = std::f32::consts::PI * (3.0 - 5f32.sqrt());
        let mut particles = Vec::with_capacity(n);
        for i in 0..n {
            let y = 1.0 - 2.0 * (i as f32 + 0.5) / n as f32;
            let r = (1.0 - y * y).sqrt();
            let th = ga * i as f32;
            let jitter = 0.90 + rand() * 0.10;
            let shell = 0.62 + rand().powf(0.45) * 0.38;
            particles.push([th.cos() * r * shell * jitter, y * shell * jitter, th.sin() * r * shell * jitter]);
        }
        let mut dust = Vec::with_capacity(90);
        for _ in 0..90 {
            dust.push([rand() * 2.0 - 1.0, rand() * 2.0 - 1.0, rand() * 2.0 - 1.0]);
        }
        Self {
            audio: Audio::new(),
            particles,
            dust,
            machine: machine_line(),
            hover: Hover::default(),
            signin_open: false,
            email: String::new(),
            signin_status: None,
        }
    }

    fn music_on(&self) -> bool {
        self.audio.as_ref().map(|a| a.music_on()).unwrap_or(false)
    }

    fn click(&self) {
        if let Some(a) = &self.audio {
            a.sfx(CLICK);
        }
    }

    fn hover_fx(&mut self, id: &'static str, hovered: bool) {
        if hovered {
            if self.hover.current != Some(id) {
                if let Some(a) = &self.audio {
                    a.sfx(HOVER);
                }
                self.hover.current = Some(id);
            }
        } else if self.hover.current == Some(id) {
            self.hover.current = None;
        }
    }

    fn draw(&mut self, ui: &mut egui::Ui) {
        let mut ctx = ui.ctx().clone();
        let rect = ui.available_rect_before_wrap();
        let (w, h) = (rect.width(), rect.height());
        let u = (0.0095 * h + 0.0036 * w).min(0.0172 * h).min(0.013 * w).clamp(10.0, 20.0);
        let edge = (0.042 * w).clamp(28.0, 96.0);
        let painter = ui.painter().clone();
        let t = ctx.input(|i| i.time) as f32;

        painter.rect_filled(rect, 0.0, BG);
        self.draw_hero(&painter, rect, u, t);
        self.draw_left(&painter, rect, u, edge);
        self.draw_top(&mut ctx, ui, &painter, rect, u, edge);
        self.draw_bottom(&mut ctx, ui, &painter, rect, u, edge);

        if self.signin_open {
            self.draw_signin(&ctx, u);
        }

        ctx.request_repaint_after(Duration::from_millis(16));
    }

    fn draw_hero(&self, p: &egui::Painter, rect: Rect, _u: f32, t: f32) {
        let center = Pos2::new(rect.left() + rect.width() * 0.67, rect.top() + rect.height() * 0.50);
        let radius = (rect.height() * 0.235).min(rect.width() * 0.13);
        let rx = rect.width() * 0.33;
        let ry = rect.height() * 0.385;

        // background atmosphere
        for i in 0..18 {
            let f = i as f32 / 18.0;
            let r = rx * (1.1 - f * 0.9);
            p.circle_filled(center, r, accent(0.006));
        }

        // outer ring + ticks
        let ring_rot = t * 0.004;
        let ellipse = |scale: f32, n: usize| -> Vec<Pos2> {
            (0..=n)
                .map(|i| {
                    let a = i as f32 / n as f32 * TAU;
                    Pos2::new(center.x + (a.cos() * rx * scale), center.y + (a.sin() * ry * scale))
                })
                .collect()
        };
        p.add(egui::Shape::line(ellipse(1.0, 180), Stroke::new(1.0, accent(0.20))));
        p.add(egui::Shape::line(ellipse(0.78, 180), Stroke::new(1.0, accent(0.07))));
        for i in 0..140 {
            let a = i as f32 / 140.0 * TAU + ring_rot;
            let (s, c) = a.sin_cos();
            let base = Pos2::new(center.x + c * rx, center.y + s * ry);
            let normal = Vec2::new(c / rx, s / ry).normalized();
            let major = i % 10 == 0;
            let len = if major { 10.0 } else { 5.0 };
            let col = if major { accent(0.65) } else { accent(0.26) };
            p.line_segment([base, base + normal * len], Stroke::new(1.0, col));
        }

        // dust
        for (i, d) in self.dust.iter().enumerate() {
            let drift = t * 0.01 + i as f32;
            let x = center.x + d[0] * rx * 1.12 + drift.sin() * 6.0;
            let y = center.y + d[1] * ry * 1.12 + drift.cos() * 5.0;
            let a = 0.03 + (d[2] + 1.0) * 0.04;
            p.circle_filled(Pos2::new(x, y), 0.7, accent(a));
        }

        // particle sphere
        let rot_y = t * 0.11;
        let rot_x = 0.20 * (t * 0.07).sin();
        let (sy, cy) = rot_y.sin_cos();
        let (sx, cx) = rot_x.sin_cos();
        for (i, q) in self.particles.iter().enumerate() {
            let [x, y, z] = *q;
            let x1 = x * cy + z * sy;
            let z1 = -x * sy + z * cy;
            let y1 = y * cx - z1 * sx;
            let z2 = y * sx + z1 * cx;
            let persp = 1.0 / (1.0 + z2 * 0.30);
            let pos = Pos2::new(center.x + x1 * radius * persp, center.y + y1 * radius * persp);
            let depth = (z2 + 1.0) * 0.5;
            let flicker = 0.75 + 0.25 * ((t * 1.3 + i as f32 * 0.37).sin() * 0.5 + 0.5);
            let alpha = (0.05 + depth * 0.65) * flicker;
            let size = 0.45 + depth * 1.05;
            let col = if depth > 0.82 {
                Color32::from_rgba_unmultiplied(235, 248, 255, (alpha.min(0.9) * 255.0) as u8)
            } else {
                Color32::from_rgba_unmultiplied(170, 215, 255, (alpha * 255.0) as u8)
            };
            p.circle_filled(pos, size, col);
        }

        // core glow
        for i in 0..26 {
            let f = i as f32 / 26.0;
            let r = radius * 0.26 * (1.0 - f) + 1.0;
            let a = 0.012 + f * 0.012;
            p.circle_filled(center, r, Color32::from_rgba_unmultiplied(220, 242, 255, (a * 255.0) as u8));
        }
        let pulse = 0.6 + 0.4 * (t * 0.7).sin();
        p.circle_filled(center, 2.2 + pulse * 0.8, Color32::from_rgba_unmultiplied(255, 255, 255, 230));
    }

    fn draw_left(&self, p: &egui::Painter, rect: Rect, u: f32, edge: f32) {
        let cy = rect.center().y;
        let x = rect.left() + edge;
        let mut y = cy - 13.2 * u;

        label(p, Pos2::new(x, y), tracked("STEP 1 OF 9"), mono((0.8 * u).max(9.0)), accent(0.92));
        y += 3.5 * u;

        label(p, Pos2::new(x, y), greeting(), display(1.65 * u), INK);
        y += 3.1 * u;

        label(p, Pos2::new(x, y), self.machine.clone(), sans(1.32 * u), INK);

        let note_y = cy - 13.2 * u + 21.3 * u;
        let sq = (0.55 * u).max(6.0);
        p.rect_filled(Rect::from_min_size(Pos2::new(x, note_y + 2.0), Vec2::splat(sq)), 0.0, GREEN);
        label(
            p,
            Pos2::new(x + 1.5 * u, note_y),
            "Nothing here leaves this computer.",
            sans(1.0 * u),
            TEXT,
        );
    }

    fn draw_top(&mut self, ctx: &mut egui::Context, ui: &mut egui::Ui, p: &egui::Painter, rect: Rect, u: f32, edge: f32) {
        let x = rect.left() + edge;
        let y = rect.top() + 30.0;
        draw_mark(p, Pos2::new(x + 8.0, y), u);
        label(
            p,
            Pos2::new(x + 1.9 * u, y - 0.5 * u),
            tracked("FONIX"),
            display(0.95 * u),
            INK,
        );

        // drag area
        let drag_rect = Rect::from_min_max(rect.min, Pos2::new(rect.right() - 150.0, rect.top() + 46.0));
        let drag = ui.interact(drag_rect, Id::new("title-drag"), Sense::drag());
        if drag.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        // window controls
        let bw = 44.0;
        let bh = 34.0;
        let top = rect.top();
        let kinds = ["min", "max", "close"];
        for (i, kind) in kinds.iter().enumerate() {
            let r = Rect::from_min_size(Pos2::new(rect.right() - bw * (3 - i) as f32, top), Vec2::new(bw, bh));
            let resp = ui.interact(r, Id::new(("wc", *kind)), Sense::click());
            if resp.hovered() {
                p.rect_filled(r, 0.0, accent(if *kind == "close" { 0.0 } else { 0.08 }));
                if *kind == "close" {
                    p.rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(255, 67, 80, 40));
                }
                ctx.set_cursor_icon(CursorIcon::PointingHand);
            }
            let col = if resp.hovered() { INK } else { DIM };
            let c = r.center();
            let stroke = Stroke::new(1.0, col);
            match *kind {
                "min" => {
                    p.line_segment([Pos2::new(c.x - 5.0, c.y), Pos2::new(c.x + 5.0, c.y)], stroke);
                }
                "max" => {
                    p.rect_stroke(
                        Rect::from_center_size(c, Vec2::splat(9.0)),
                        0.0,
                        stroke,
                        egui::StrokeKind::Inside,
                    );
                }
                _ => {
                    p.line_segment([Pos2::new(c.x - 4.5, c.y - 4.5), Pos2::new(c.x + 4.5, c.y + 4.5)], stroke);
                    p.line_segment([Pos2::new(c.x + 4.5, c.y - 4.5), Pos2::new(c.x - 4.5, c.y + 4.5)], stroke);
                }
            }
            if resp.clicked() {
                self.click();
                match *kind {
                    "min" => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                    "max" => {
                        let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
                    }
                    _ => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                }
            }
        }
    }

    fn draw_bottom(&mut self, ctx: &mut egui::Context, ui: &mut egui::Ui, p: &egui::Painter, rect: Rect, u: f32, edge: f32) {
        let btn_h = 2.6 * u;
        let bottom = rect.bottom() - 1.5 * u;
        let music_rect = Rect::from_min_size(
            Pos2::new(rect.right() - edge - 9.6 * u, bottom - btn_h),
            Vec2::new(9.6 * u, btn_h),
        );

        // music button
        let music_resp = ui.interact(music_rect, Id::new("music"), Sense::click());
        self.hover_fx("music", music_resp.hovered());
        if music_resp.hovered() {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        let on = self.music_on();
        let bg = if on { accent(0.09) } else { accent(0.04) };
        p.rect_filled(music_rect, 0.0, if music_resp.hovered() { accent(0.17) } else { bg });
        let icon_col = if on { accent(1.0) } else { DIM };
        let ix = music_rect.left() + 0.9 * u;
        let iy = music_rect.center().y;
        draw_speaker(p, Pos2::new(ix, iy), 1.35 * u, on, icon_col);
        label(
            p,
            Pos2::new(ix + 2.0 * u, iy - 0.5 * u),
            if on { "Music on" } else { "Music off" },
            sans((1.0 * u).max(12.0)),
            if on { INK } else { DIM },
        );
        if music_resp.clicked() {
            self.click();
            if let Some(a) = &self.audio {
                a.toggle_music();
            }
        }

        // sign in link
        let link = "Already have Fonix? Sign in";
        let galley = p.layout_no_wrap(link.to_owned(), sans(1.0 * u), DIM);
        let link_pos = Pos2::new(music_rect.left() - 2.0 * u - galley.size().x, music_rect.center().y - galley.size().y * 0.5);
        let link_rect = Rect::from_min_size(link_pos, galley.size());
        let link_resp = ui.interact(link_rect, Id::new("signin"), Sense::click());
        self.hover_fx("signin", link_resp.hovered());
        if link_resp.hovered() {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        let link_col = if link_resp.hovered() { INK } else { DIM };
        p.galley(link_pos, galley, link_col);
        if link_resp.clicked() {
            self.click();
            self.signin_open = true;
        }

        // progress dashes
        let dash_w = 2.4 * u;
        let gap = 0.4 * u;
        let dy = music_rect.center().y - 1.5;
        for i in 0..9 {
            let x = rect.left() + edge + i as f32 * (dash_w + gap);
            let r = Rect::from_min_size(Pos2::new(x, dy), Vec2::new(dash_w, 3.0));
            if i == 0 {
                p.rect_filled(r.expand(1.0), 0.0, accent(0.10));
                p.rect_filled(r, 0.0, HOT);
            } else {
                p.rect_filled(r, 0.0, accent(0.16));
            }
        }
    }

    fn draw_signin(&mut self, ctx: &egui::Context, u: f32) {
        let screen = ctx.content_rect();
        let mut open = true;
        egui::Area::new(Id::new("signin-veil"))
            .fixed_pos(screen.min)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let (r, _) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(r, 0.0, Color32::from_black_alpha(170));
            });

        let w = 26.0 * u;
        egui::Window::new("signin")
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .fixed_size([w, 0.0])
            .frame(
                egui::Frame::NONE
                    .fill(Color32::from_rgb(4, 11, 17))
                    .stroke(Stroke::new(1.0, accent(0.25)))
                    .inner_margin(egui::Margin::same((1.8 * u) as i8)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(0.0, 1.0 * u);
                ui.label(egui::RichText::new("Sign in").font(display(2.0 * u)).color(INK));
                ui.add_space(0.7 * u);
                ui.label(egui::RichText::new("Use your Fonix account to continue.").font(sans(1.0 * u)).color(DIM));
                ui.add_space(1.4 * u);
                ui.label(egui::RichText::new("EMAIL").font(mono(0.75 * u)).color(DIM));
                ui.add_space(0.4 * u);
                let edit = egui::TextEdit::singleline(&mut self.email)
                    .hint_text("you@example.com")
                    .font(sans(1.1 * u))
                    .desired_width(f32::INFINITY);
                let resp = ui.add(edit);
                if resp.changed() || resp.gained_focus() {
                    self.signin_status = None;
                }
                ui.add_space(1.2 * u);
                let go = ui.add_sized(
                    [ui.available_width(), 2.6 * u],
                    egui::Button::new(egui::RichText::new(tracked("CONTINUE")).font(display(1.0 * u)).color(INK))
                        .fill(accent(0.12)),
                );
                if go.clicked() {
                    self.click();
                    if self.email.contains('@') && self.email.contains('.') {
                        self.signin_status = Some("Neon sign-in connects here in the next step.".into());
                    } else {
                        self.signin_status = Some("Enter a valid email address.".into());
                    }
                }
                if let Some(status) = &self.signin_status {
                    ui.add_space(0.9 * u);
                    ui.label(egui::RichText::new(status).font(sans(0.9 * u)).color(accent(0.85)));
                }
                ui.add_space(1.0 * u);
                let close = ui.add(
                    egui::Button::new(egui::RichText::new("Close").font(sans(0.9 * u)).color(DIM))
                        .frame(false),
                );
                if close.clicked() {
                    self.click();
                    open = false;
                }
            });
        if !open {
            self.signin_open = false;
        }
    }
}

fn label(p: &egui::Painter, pos: Pos2, text: impl Into<String>, font: FontId, color: Color32) -> Rect {
    let galley = p.layout_no_wrap(text.into(), font, color);
    let rect = Rect::from_min_size(pos, galley.size());
    p.galley(pos, galley, color);
    rect
}

fn draw_mark(p: &egui::Painter, c: Pos2, u: f32) {
    let s = u * 0.55;
    let col = Color32::from_rgba_unmultiplied(242, 250, 253, 235);
    let stroke = Stroke::new(1.0, col);
    // antennae
    p.line_segment([Pos2::new(c.x - 1.0, c.y - s * 0.2), Pos2::new(c.x - s * 0.75, c.y - s)], stroke);
    p.line_segment([Pos2::new(c.x + 1.0, c.y - s * 0.2), Pos2::new(c.x + s * 0.75, c.y - s)], stroke);
    // four wings
    for (dx, dy) in [(-1.0f32, -0.35f32), (1.0, -0.35), (-0.85, 0.75), (0.85, 0.75)] {
        let tip = Pos2::new(c.x + dx * s, c.y + dy * s);
        let mid = Pos2::new(c.x + dx * s * 0.45, c.y + dy * s * 0.25);
        p.line_segment([c, mid], stroke);
        p.line_segment([mid, tip], stroke);
    }
    p.circle_filled(c, 1.2, col);
}

fn draw_speaker(p: &egui::Painter, c: Pos2, s: f32, on: bool, col: Color32) {
    let stroke = Stroke::new(1.4, col);
    let body = Rect::from_center_size(Pos2::new(c.x - s * 0.30, c.y), Vec2::new(s * 0.28, s * 0.30));
    p.rect_filled(body, 0.0, col);
    let cone = vec![
        Pos2::new(c.x - s * 0.16, c.y - s * 0.18),
        Pos2::new(c.x + s * 0.12, c.y - s * 0.48),
        Pos2::new(c.x + s * 0.12, c.y + s * 0.48),
        Pos2::new(c.x - s * 0.16, c.y + s * 0.18),
    ];
    p.add(egui::Shape::convex_polygon(cone, col, Stroke::NONE));
    if on {
        for (i, r) in [0.38f32, 0.62].iter().enumerate() {
            let mut pts = Vec::new();
            for k in 0..=10 {
                let a = -0.9 + k as f32 / 10.0 * 1.8;
                pts.push(Pos2::new(c.x + s * 0.18 + a.cos() * s * r, c.y + a.sin() * s * r));
            }
            p.add(egui::Shape::line(pts, Stroke::new(1.4, col.gamma_multiply(0.9 - i as f32 * 0.2))));
        }
    } else {
        p.line_segment([Pos2::new(c.x - s * 0.55, c.y - s * 0.55), Pos2::new(c.x + s * 0.55, c.y + s * 0.55)], stroke);
    }
}

impl eframe::App for FonixApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }
}

fn main() -> eframe::Result {
    // Intel's Vulkan driver (igvk64.dll) crashes on this GPU; use DX12 on Windows.
    let mut wgpu_options = eframe::WgpuConfiguration::default();
    #[cfg(target_os = "windows")]
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1366.0, 768.0])
            .with_min_inner_size([1024.0, 600.0])
            .with_decorations(false)
            .with_title("FONIX"),
        wgpu_options,
        ..Default::default()
    };
    eframe::run_native(
        "FONIX",
        options,
        Box::new(|cc| Ok(Box::new(FonixApp::new(cc)))),
    )
}
