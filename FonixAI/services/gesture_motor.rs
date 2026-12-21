// Port of FONIX-GEN1/Fonix/services/gesture-motor.js.
//
// The gesture motor: glide math to HUD targets, yield on real mouse movement,
// held-button watchdog, wheel accumulation, platform key map. `InputBackend`
// performs the writes (`NullInput` = unavailable) and the host drives `tick`.

pub const TICK_MS: f64 = 16.0;
pub const GLIDE_TAU_MS: f64 = 34.0;
pub const IDLE_STOP_MS: f64 = 250.0;
pub const YIELD_DIP: f64 = 10.0;
pub const BUTTON_WATCHDOG_MS: f64 = 1500.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Default for Bounds {
    fn default() -> Self {
        Self { x: 0.0, y: 0.0, width: 1920.0, height: 1080.0 }
    }
}

/// Where motor commands end up. Every method returns whether the action ran.
pub trait InputBackend {
    fn move_mouse(&mut self, x: i32, y: i32) -> bool;
    fn drag_mouse(&mut self, x: i32, y: i32, button: &str) -> bool;
    fn mouse_toggle(&mut self, down: bool, button: &str) -> bool;
    fn scroll_mouse(&mut self, dx: i32, dy: i32) -> bool;
    fn key_tap(&mut self, key: &str, mods: &[&str]) -> bool;
    /// Cursor in DIP, or `None` when this platform cannot read it.
    fn cursor(&mut self) -> Option<Point> {
        None
    }
}

/// Honest no-op backend: nothing is moved or pressed.
#[derive(Default)]
pub struct NullInput;

impl InputBackend for NullInput {
    fn move_mouse(&mut self, _x: i32, _y: i32) -> bool {
        false
    }
    fn drag_mouse(&mut self, _x: i32, _y: i32, _button: &str) -> bool {
        false
    }
    fn mouse_toggle(&mut self, _down: bool, _button: &str) -> bool {
        false
    }
    fn scroll_mouse(&mut self, _dx: i32, _dy: i32) -> bool {
        false
    }
    fn key_tap(&mut self, _key: &str, _mods: &[&str]) -> bool {
        false
    }
}

pub fn current_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

// Wheel action -> key name (robotjs names) + modifiers. "command" = Windows key / Mac Cmd.
const WIN32_KEYS: &[(&str, &str, &[&str])] = &[
    ("taskview", "tab", &["command"]),
    ("desktop", "d", &["command"]),
    ("screenshot", "s", &["command", "shift"]),
    ("back", "left", &["alt"]),
    ("forward", "right", &["alt"]),
    ("playpause", "audio_play", &[]),
    ("vol_up", "audio_vol_up", &[]),
    ("vol_down", "audio_vol_down", &[]),
];

const DARWIN_KEYS: &[(&str, &str, &[&str])] = &[
    ("taskview", "up", &["control"]), // Mission Control
    ("desktop", "f11", &[]),
    ("screenshot", "5", &["command", "shift"]),
    ("back", "[", &["command"]),
    ("forward", "]", &["command"]),
    ("playpause", "audio_play", &[]),
    ("vol_up", "audio_vol_up", &[]),
    ("vol_down", "audio_vol_down", &[]),
];

/// `KEYS[platform] || KEYS.win32`.
pub fn keys(platform: &str) -> &'static [(&'static str, &'static str, &'static [&'static str])] {
    if platform == "darwin" {
        DARWIN_KEYS
    } else {
        WIN32_KEYS
    }
}

pub fn key_for(platform: &str, id: &str) -> Option<(&'static str, &'static [&'static str])> {
    keys(platform)
        .iter()
        .find(|(name, _, _)| *name == id)
        .map(|(_, key, mods)| (*key, *mods))
}

/// One wheel "notch": Windows = WHEEL_DELTA (120), Mac = pixels.
pub fn notch(platform: &str) -> f64 {
    if platform == "darwin" {
        24.0
    } else {
        120.0
    }
}

fn finite(v: f64) -> bool {
    v.is_finite()
}

fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

fn clamp01(v: f64) -> f64 {
    clamp(v, 0.0, 1.0)
}

fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

pub struct GestureMotor<B: InputBackend = NullInput> {
    input: B,
    platform: &'static str,
    display: Bounds,
    engaged: bool,
    goal: Option<Point>,
    cur: Option<Point>,
    last_set: Option<Point>,
    last_tick: f64,
    last_goal_at: f64,
    last_hud_at: f64,
    held: Vec<String>,
    scroll_rest: Point,
    timer: bool,
    yielded: bool,
    transform: Option<Box<dyn Fn(f64, f64) -> (f64, f64)>>,
}

impl GestureMotor<NullInput> {
    pub fn new() -> Self {
        Self::with_input(NullInput)
    }
}

impl Default for GestureMotor<NullInput> {
    fn default() -> Self {
        Self::new()
    }
}

impl<B: InputBackend> GestureMotor<B> {
    pub fn with_input(input: B) -> Self {
        Self {
            input,
            platform: current_platform(),
            display: Bounds::default(),
            engaged: false,
            goal: None,
            cur: None,
            last_set: None,
            last_tick: 0.0,
            last_goal_at: 0.0,
            last_hud_at: 0.0,
            held: Vec::new(),
            scroll_rest: Point { x: 0.0, y: 0.0 },
            timer: false,
            yielded: false,
            transform: None,
        }
    }

    pub fn input(&mut self) -> &mut B {
        &mut self.input
    }

    /// DIP -> physical pixels (Windows DPI scaling). Identity when unset.
    pub fn set_transform(&mut self, transform: Box<dyn Fn(f64, f64) -> (f64, f64)>) {
        self.transform = Some(transform);
    }

    pub fn platform(&self) -> &'static str {
        self.platform
    }

    /// The screen being controlled (DIP bounds).
    pub fn set_display(&mut self, bounds: Bounds) {
        if !(bounds.width > 0.0) || !(bounds.height > 0.0) {
            return;
        }
        self.display = bounds;
    }

    /// The HUD is alive (call it for every message from it).
    pub fn touch(&mut self, now: f64) {
        self.last_hud_at = now;
    }

    pub fn to_dip(&self, nx: f64, ny: f64) -> Point {
        let d = self.display;
        Point { x: d.x + clamp01(nx) * (d.width - 1.0), y: d.y + clamp01(ny) * (d.height - 1.0) }
    }

    pub fn engage(&mut self, on: bool) {
        if on {
            self.engaged = true;
            let cursor = self.cursor();
            self.cur = Some(cursor);
            self.goal = None;
            self.last_set = None;
            return;
        }
        self.engaged = false;
        self.release_all();
        self.goal = None;
        self.last_set = None;
        self.stop_timer();
    }

    pub fn target(&mut self, nx: f64, ny: f64, now: f64) {
        if !self.engaged || !finite(nx) || !finite(ny) {
            return;
        }
        self.goal = Some(self.to_dip(nx, ny));
        self.last_goal_at = now;
        self.last_hud_at = now;
        if self.cur.is_none() {
            let cursor = self.cursor();
            self.cur = Some(cursor);
        }
        self.start_timer();
    }

    pub fn down(&mut self, button: &str, nx: f64, ny: f64, now: f64) {
        if !self.engaged || (button != "left" && button != "right") {
            return;
        }
        self.last_hud_at = now;
        if finite(nx) && finite(ny) {
            // The click happens exactly there: no glide, straight to the point.
            let p = self.to_dip(nx, ny);
            self.goal = Some(p);
            self.cur = Some(p);
            self.place(p);
        }
        if !self.input.mouse_toggle(true, button) {
            return;
        }
        if !self.held.iter().any(|b| b.as_str() == button) {
            self.held.push(button.to_string());
        }
        self.start_timer();
    }

    pub fn up(&mut self, button: &str) {
        let Some(index) = self.held.iter().position(|b| b.as_str() == button) else { return };
        self.held.remove(index);
        let _ = self.input.mouse_toggle(false, button);
    }

    pub fn release_all(&mut self) {
        let held = self.held.clone();
        for button in held {
            self.up(&button);
        }
    }

    /// dx / dy in notches (+y = up, +x = right). Half notches are kept.
    pub fn scroll(&mut self, dx: f64, dy: f64) {
        if !self.engaged || !finite(dx) || !finite(dy) {
            return;
        }
        let unit = notch(self.platform);
        self.scroll_rest.x += clamp(dx, -40.0, 40.0) * unit;
        self.scroll_rest.y += clamp(dy, -40.0, 40.0) * unit;
        let ix = self.scroll_rest.x.trunc();
        let iy = self.scroll_rest.y.trunc();
        self.scroll_rest.x -= ix;
        self.scroll_rest.y -= iy;
        if ix == 0.0 && iy == 0.0 {
            return;
        }
        let _ = self.input.scroll_mouse(ix as i32, iy as i32);
    }

    /// Runs a named wheel action. `true` when it ran.
    pub fn action(&mut self, id: &str) -> bool {
        match key_for(self.platform, id) {
            None => false,
            Some((key, mods)) => self.input.key_tap(key, mods),
        }
    }

    pub fn dispose(&mut self) {
        self.engage(false);
    }

    pub fn held_buttons(&self) -> &[String] {
        &self.held
    }

    pub fn position(&self) -> Option<Point> {
        self.cur
    }

    pub fn last_set(&self) -> Option<Point> {
        self.last_set
    }

    /// Whether the host should keep calling `tick`.
    pub fn wants_tick(&self) -> bool {
        self.timer
    }

    /// True once after the real mouse took over (JS `onYield`).
    pub fn take_yield(&mut self) -> bool {
        std::mem::take(&mut self.yielded)
    }

    // ── Clock ─────────────────────────────────────────────────────────────

    pub fn tick(&mut self, now: f64) {
        let dt = if self.last_tick != 0.0 { (now - self.last_tick).min(100.0) } else { TICK_MS };
        self.last_tick = now;

        // Button held + HUD silent = let go (a stuck mouse button is the worst).
        if !self.held.is_empty() && now - self.last_hud_at > BUTTON_WATCHDOG_MS {
            self.release_all();
        }

        let (Some(goal), Some(mut cur)) = (self.goal, self.cur) else {
            if self.held.is_empty() {
                self.stop_timer();
            }
            return;
        };

        // Real mouse moved the cursor? Give control back to the user.
        if let Some(last_set) = self.last_set {
            let actual = self.cursor();
            let dist = ((actual.x - last_set.x).powi(2) + (actual.y - last_set.y).powi(2)).sqrt();
            if dist > YIELD_DIP {
                self.engage(false);
                self.yielded = true;
                return;
            }
        }

        let a = 1.0 - (-dt / GLIDE_TAU_MS).exp();
        cur.x += (goal.x - cur.x) * a;
        cur.y += (goal.y - cur.y) * a;
        if (goal.x - cur.x).abs() < 0.4 && (goal.y - cur.y).abs() < 0.4 {
            cur.x = goal.x;
            cur.y = goal.y;
        }
        self.cur = Some(cur);

        let rx = js_round(cur.x);
        let ry = js_round(cur.y);
        let needs_place = match self.last_set {
            None => true,
            Some(last) => rx != js_round(last.x) || ry != js_round(last.y),
        };
        if needs_place {
            self.place(Point { x: rx, y: ry });
        }

        let settled = cur.x == goal.x && cur.y == goal.y;
        if settled && now - self.last_goal_at > IDLE_STOP_MS && self.held.is_empty() {
            self.stop_timer();
        }
    }

    fn place(&mut self, p: Point) {
        let (px, py) = match &self.transform {
            Some(transform) => transform(p.x, p.y),
            None => (p.x, p.y),
        };
        let x = js_round(px) as i32;
        let y = js_round(py) as i32;
        // On the Mac a held button needs a "drag" event or apps ignore the drag.
        if self.platform == "darwin" && !self.held.is_empty() {
            let button = self.held[0].clone();
            let _ = self.input.drag_mouse(x, y, &button);
        } else {
            let _ = self.input.move_mouse(x, y);
        }
        self.last_set = Some(p);
    }

    fn cursor(&mut self) -> Point {
        if let Some(p) = self.input.cursor() {
            if finite(p.x) && finite(p.y) {
                return p;
            }
        }
        Point {
            x: self.display.x + self.display.width / 2.0,
            y: self.display.y + self.display.height / 2.0,
        }
    }

    fn start_timer(&mut self) {
        if self.timer {
            return;
        }
        self.last_tick = 0.0;
        self.timer = true;
    }

    fn stop_timer(&mut self) {
        if !self.timer {
            return;
        }
        self.timer = false;
    }
}
