// Port of FONIX-GEN1/Fonix/services/desktop-presence.js.
//
// The floating overlay / background state machine: prefs file, minimize and
// restore, mic-busy and full-screen hiding, active-linger, pointer hold,
// ghosting while a screen agent works, command validation and the state shape
// the renderer reads. Electron window creation, the living wallpaper and the
// native presence helper are not ported: window actions leave as effects for
// the host and the wallpaper always reports "unsupported".

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

// ── Overlay geometry (CSS px = DIP; same numbers as src/lib/presence/layout.ts) ──
pub const STAGE_S: i64 = 150;
pub const STAGE_M: i64 = 210;
pub const STAGE_L: i64 = 280;
pub const CAPTION: i64 = 34;
pub const BAR: i64 = 52;
pub const GAP: i64 = 6;
pub const BELOW: i64 = 336;
pub const MIN_WIDTH: i64 = 412;
pub const SIDE: i64 = 48;

pub const HIDE_ANIMATION_MS: i64 = 220;
pub const GHOST_POLL_MS: i64 = 600;
pub const WALLPAPER_START_DELAY_MS: i64 = 3_000;
pub const WALLPAPER_MAX_RETRIES: u32 = 3;
pub const WALLPAPER_FADE_IN_MS: i64 = 900;
pub const WALLPAPER_FADE_OUT_MS: i64 = 600;
pub const ACTIVE_LINGER_MS: i64 = 4_000;
pub const MIC_HIDE_AFTER_MS: i64 = 6_000;
pub const POINTER_LEAVE_SYNC_MS: i64 = 650;

const COMMANDS: [&str; 6] = ["toggle", "mute", "lane", "stop-work", "settings", "ptt"];
const PTT_STATES: [&str; 2] = ["down", "up"];
const LANES: [&str; 2] = ["beta", "standard"];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self { x, y, width, height }
    }

    pub fn to_json(self) -> Value {
        json!({ "x": self.x, "y": self.y, "width": self.width, "height": self.height })
    }

    fn from_json(value: &Value) -> Self {
        Self {
            x: value.get("x").and_then(Value::as_i64).unwrap_or(0) as i32,
            y: value.get("y").and_then(Value::as_i64).unwrap_or(0) as i32,
            width: value.get("width").and_then(Value::as_i64).unwrap_or(0) as i32,
            height: value.get("height").and_then(Value::as_i64).unwrap_or(0) as i32,
        }
    }
}

fn clamp_i64(value: i64, lo: i64, hi: i64) -> i64 {
    hi.min(lo.max(value))
}

fn stage_for(size: &str) -> i64 {
    match size {
        "s" => STAGE_S,
        "l" => STAGE_L,
        _ => STAGE_M,
    }
}

/// Overlay window size for a stage size: `{ width, height, stage }`.
pub fn overlay_box(size: &str) -> Value {
    let stage = stage_for(size);
    json!({
        "width": MIN_WIDTH.max(stage + SIDE * 2),
        "height": stage + 4 + CAPTION + BAR + 8 + GAP + BELOW,
        "stage": stage,
    })
}

/// Keep a box inside a work area: `{ x, y }`.
pub fn clamp_to_area(box_: &Value, area: &Value) -> Value {
    let b = Rect::from_json(box_);
    let a = Rect::from_json(area);
    json!({
        "x": clamp_i64(b.x as i64, a.x as i64, (a.x + a.width - b.width) as i64),
        "y": clamp_i64(b.y as i64, a.y as i64, (a.y + a.height - b.height) as i64),
    })
}

/// Combined box of all displays (DIP).
pub fn virtual_bounds(displays: &[Rect]) -> Rect {
    if displays.is_empty() {
        return Rect::default();
    }
    let left = displays.iter().map(|d| d.x).min().unwrap_or(0);
    let top = displays.iter().map(|d| d.y).min().unwrap_or(0);
    let right = displays.iter().map(|d| d.x + d.width).max().unwrap_or(0);
    let bottom = displays.iter().map(|d| d.y + d.height).max().unwrap_or(0);
    Rect::new(left, top, right - left, bottom - top)
}

/// Our own exe / sidecars: if these take the mic it is not a meeting.
/// Registry paths use '#', compared lowercase as prefixes ('*' = suffix only).
pub fn own_mic_paths(
    exe_dir: Option<&Path>,
    resources_dir: Option<&Path>,
    app_path: Option<&Path>,
    user_data_dir: Option<&Path>,
    packaged: bool,
) -> Vec<String> {
    fn to_key(path: &str) -> String {
        let mut out = String::new();
        let mut last_sep = false;
        for ch in path.chars() {
            if ch == '\\' || ch == '/' {
                if !last_sep {
                    out.push('#');
                }
                last_sep = true;
            } else {
                out.push(ch);
                last_sep = false;
            }
        }
        out.to_lowercase()
    }
    fn add(list: &mut BTreeMap<String, ()>, path: Option<&Path>) {
        if let Some(path) = path {
            let key = to_key(&path.to_string_lossy());
            let key = key.trim_end_matches('#');
            if !key.is_empty() {
                list.insert(format!("{key}#"), ());
            }
        }
    }
    let mut list: BTreeMap<String, ()> = BTreeMap::new();
    add(&mut list, exe_dir);
    add(&mut list, resources_dir);
    add(&mut list, app_path);
    add(&mut list, user_data_dir);
    // Dev wake word runs on the system Python (path unknown): treat it as ours.
    if !packaged {
        list.insert("*#python.exe".to_string(), ());
        list.insert("*#pythonw.exe".to_string(), ());
    }
    list.into_keys().collect()
}

// ── Prefs ────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub struct Prefs {
    pub enabled: bool,
    pub size: String,
    pub wallpaper: bool,
    pub show: String,
    pub hide_in_calls: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            enabled: false,
            size: "m".to_string(),
            wallpaper: false,
            show: "always".to_string(),
            hide_in_calls: true,
        }
    }
}

impl Prefs {
    pub fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "size": self.size,
            "wallpaper": self.wallpaper,
            "show": self.show,
            "hideInCalls": self.hide_in_calls,
        })
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ScreenState {
    fullscreen: bool,
    covered: bool,
    mic: bool,
}

/// What the host must do to real windows. Every `_sendTo` becomes a `send`.
pub struct DesktopPresence {
    now: i64,
    file: PathBuf,
    prefs: Prefs,
    background: bool,
    face_locked: bool,
    host_ready: bool,
    main_minimized: bool,
    snapshot: Option<Value>,

    overlay_created: bool,
    overlay_loaded: bool,
    want_overlay: bool,
    overlay_on_screen: bool,
    hide_at: Option<i64>,
    destroy_at: Option<i64>,

    screen: ScreenState,
    mic_hidden: bool,
    mic_at: Option<i64>,
    pointer_inside: bool,
    pointer_at: Option<i64>,
    active_until: i64,
    was_active: bool,
    active_at: Option<i64>,
    system_locked: bool,
    suspended: bool,
    on_battery: bool,

    ghost: bool,
    frames_wanted: bool,

    work_area: Rect,
    effects: Vec<Value>,
}

impl DesktopPresence {
    pub fn new(user_data_dir: &Path, now: i64) -> Self {
        let file = user_data_dir.join("desktop-presence.json");
        let prefs = load_prefs(&file);
        Self {
            now,
            file,
            prefs,
            background: false,
            face_locked: false,
            host_ready: false,
            main_minimized: false,
            snapshot: None,
            overlay_created: false,
            overlay_loaded: false,
            want_overlay: false,
            overlay_on_screen: false,
            hide_at: None,
            destroy_at: None,
            screen: ScreenState::default(),
            mic_hidden: false,
            mic_at: None,
            pointer_inside: false,
            pointer_at: None,
            active_until: 0,
            was_active: false,
            active_at: None,
            system_locked: false,
            suspended: false,
            on_battery: false,
            ghost: false,
            frames_wanted: false,
            work_area: Rect::default(),
            effects: Vec::new(),
        }
    }

    pub fn drain_effects(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.effects)
    }

    fn emit(&mut self, effect: Value) {
        self.effects.push(effect);
    }

    fn send(&mut self, target: &str, channel: &str, payload: Value) {
        self.emit(json!({ "kind": "send", "target": target, "channel": channel, "payload": payload }));
    }

    // ── Wiring from the host ─────────────────────────────────────────────

    pub fn set_main_attached(&mut self) {
        self.host_ready = false;
    }

    pub fn on_main_closed(&mut self) {
        self.host_ready = false;
        self.destroy_all();
    }

    /// Host knows the main window was minimized / restored / shown.
    pub fn on_main_minimize(&mut self) {
        self.main_minimized = true;
        if !self.prefs.enabled || !self.host_ready || self.face_locked {
            return;
        }
        self.want_overlay = true;
        self.ensure_overlay();
        self.sync_overlay();
        self.after_overlay_change();
    }

    pub fn on_main_restore(&mut self) {
        self.main_minimized = false;
        if !self.want_overlay {
            return;
        }
        self.want_overlay = false;
        self.sync_overlay();
        self.after_overlay_change();
    }

    /// Face Lock (app lock) is on: the character leaves the desktop.
    pub fn set_face_locked(&mut self, locked: bool) {
        self.face_locked = locked;
        if locked && self.want_overlay {
            self.want_overlay = false;
            self.sync_overlay();
            self.after_overlay_change();
        }
    }

    /// Quiet start: main window hidden (`true`) or in front of the user.
    pub fn set_background(&mut self, on: bool) {
        let next = on;
        if next == self.background {
            return;
        }
        self.background = next;
        if next {
            self.present_for_background();
        }
    }

    /// Main window bounds and the work area of its display (host's `screen`).
    pub fn set_work_area(&mut self, area: Rect) {
        self.work_area = area;
    }

    pub fn on_battery(&self) -> bool {
        self.on_battery
    }

    pub fn set_system_locked(&mut self, locked: bool) {
        self.system_locked = locked;
        self.refresh_active();
    }

    pub fn set_suspended(&mut self, suspended: bool) {
        self.suspended = suspended;
        self.refresh_active();
    }

    pub fn set_on_battery(&mut self, on_battery: bool) {
        self.on_battery = on_battery;
    }

    /// Equivalent of `ipcMain.on('presence:host-ready')`.
    pub fn host_ready(&mut self, ready: bool) {
        let next = ready;
        if next == self.host_ready {
            return;
        }
        self.host_ready = next;
        if !next && self.want_overlay {
            self.want_overlay = false;
            self.sync_overlay();
            self.after_overlay_change();
        }
        if next {
            if self.background {
                self.present_for_background();
            } else if self.main_minimized {
                self.on_main_minimize();
            }
        }
        self.send_host_config(true);
    }

    /// `presence:snapshot` from the main window.
    pub fn on_snapshot(&mut self, snapshot: &Value) {
        if !snapshot.is_object() {
            return;
        }
        self.snapshot = Some(snapshot.clone());
        self.send("overlay", "presence:snapshot", snapshot.clone());
        self.send("wallpaper", "presence:snapshot", snapshot.clone());
        self.on_activity();
    }

    /// `presence:frame` from the main window; `None` when the frame is bad.
    pub fn on_frame(&mut self, frame: &Value) -> Option<Value> {
        if !frame.is_object() {
            return None;
        }
        let clean = json!({
            "ai": clamp01(frame.get("ai").and_then(Value::as_f64)),
            "mic": clamp01(frame.get("mic").and_then(Value::as_f64)),
            "rms": clamp01(frame.get("rms").and_then(Value::as_f64)),
            "airms": clamp01(frame.get("airms").and_then(Value::as_f64)),
        });
        if self.overlay_on_screen {
            self.send("overlay", "presence:frame", clean.clone());
        }
        Some(clean)
    }

    /// `presence:overlay-ready`.
    pub fn overlay_ready(&mut self) {
        self.overlay_created = true;
        self.overlay_loaded = true;
        let state = self.state();
        self.send("overlay", "presence:state", state);
        if let Some(snapshot) = &self.snapshot {
            self.send("overlay", "presence:snapshot", snapshot.clone());
        }
        self.sync_overlay();
        self.after_overlay_change();
    }

    /// `presence:hit`: the renderer wants mouse events or not.
    pub fn set_interactive(&mut self, interactive: bool) {
        if interactive != self.pointer_inside {
            self.pointer_inside = interactive;
            self.pointer_at = None;
            // Mouse left: look again shortly (the menu has closed by then).
            if !interactive {
                self.pointer_at = Some(self.now + POINTER_LEAVE_SYNC_MS);
            }
        }
        let ignore = self.ghost || !interactive;
        let forward = !self.ghost && !interactive;
        self.emit(json!({ "kind": "overlay_interactive", "ignore": ignore, "forward": forward }));
    }

    /// `presence:command` from the overlay. Returns the forwarded command.
    pub fn command(&mut self, command: &Value) -> Option<Value> {
        let kind = command.get("type").and_then(Value::as_str)?;
        if !COMMANDS.contains(&kind) {
            return None;
        }
        if kind == "lane" {
            let lane = command.get("lane").and_then(Value::as_str).unwrap_or("");
            if !LANES.contains(&lane) {
                return None;
            }
        }
        if kind == "ptt" {
            let state = command.get("state").and_then(Value::as_str)?;
            if !PTT_STATES.contains(&state) {
                return None;
            }
            let held = command.get("held").and_then(Value::as_f64).unwrap_or(0.0).round() as i64;
            let forwarded = json!({ "type": "ptt", "state": state, "held": clamp_i64(held, 0, 600_000) });
            self.send("main", "presence:command", forwarded.clone());
            return Some(forwarded);
        }
        // Settings open in the big window: bring it forward first.
        if kind == "settings" {
            self.open_main();
        }
        let mut forwarded = Map::new();
        forwarded.insert("type".to_string(), json!(kind));
        if let Some(lane) = command.get("lane") {
            forwarded.insert("lane".to_string(), lane.clone());
        }
        let forwarded = Value::Object(forwarded);
        self.send("main", "presence:command", forwarded.clone());
        Some(forwarded)
    }

    /// `presence:open-main` from the overlay.
    pub fn open_main(&mut self) {
        self.emit(json!({ "kind": "open_main" }));
        self.on_main_restore();
    }

    /// `presence:get-state` / `presence:set-prefs` answer.
    pub fn state(&self) -> Value {
        json!({
            "prefs": {
                "enabled": self.prefs.enabled,
                "size": self.prefs.size,
                "wallpaper": self.prefs.wallpaper,
                "show": self.prefs.show,
                "hideInCalls": self.prefs.hide_in_calls,
            },
            "supported": { "overlay": true, "wallpaper": false },
            "overlay": self.want_overlay,
            "wallpaper": {
                // shortcut: the living-wallpaper window machinery is host-side,
                // upgrade when the presence helper can parent a Tauri window.
                "status": "unsupported",
                "error": Value::Null,
            },
        })
    }

    pub fn prefs(&self) -> &Prefs {
        &self.prefs
    }

    /// `presence:set-prefs`.
    pub fn set_prefs(&mut self, patch: &Value) -> Value {
        if !patch.is_object() {
            return self.state();
        }
        let before = self.prefs.clone();
        if let Some(enabled) = patch.get("enabled").and_then(Value::as_bool) {
            self.prefs.enabled = enabled;
        }
        if patch.get("wallpaper").and_then(Value::as_bool).is_some() {
            // No native helper: the toggle cannot turn anything on.
            self.prefs.wallpaper = false;
        }
        // size / show / hideInCalls are fixed (14 Nov): a normal size, always the
        // thin bar, hide by itself in calls. Old patches are normalized too.
        let defaults = Prefs::default();
        self.prefs.size = defaults.size;
        self.prefs.show = defaults.show;
        self.prefs.hide_in_calls = defaults.hide_in_calls;
        self.save_prefs();

        let turned_off = patch.get("enabled").and_then(Value::as_bool) == Some(false)
            && (before.enabled || self.background);
        if turned_off {
            if self.background {
                self.background = false;
            }
            // Floating off: disappear softly first, then destroy the window.
            self.want_overlay = false;
            self.sync_overlay();
            self.destroy_at = Some(self.now + HIDE_ANIMATION_MS + 80);
            self.after_overlay_change();
        }
        if before.size != self.prefs.size {
            self.place_overlay();
        }
        if before.show != self.prefs.show || before.hide_in_calls != self.prefs.hide_in_calls {
            self.resync();
        }
        // Wallpaper transitions are no-ops without a native helper.
        self.broadcast_state();
        self.state()
    }

    // ── Screen / mic ────────────────────────────────────────────────────

    /// Equivalent of the native helper's `screen` event.
    pub fn on_screen_state(&mut self, fullscreen: bool, covered: bool, mic: bool) {
        let next = ScreenState { fullscreen, covered, mic };
        let changed = next.fullscreen != self.screen.fullscreen || next.covered != self.screen.covered;
        let mic_changed = next.mic != self.screen.mic;
        self.screen = next;
        if mic_changed {
            self.on_mic_busy(next.mic);
        }
        if !changed {
            return;
        }
        self.sync_overlay();
        self.refresh_active();
    }

    fn on_mic_busy(&mut self, busy: bool) {
        self.mic_at = None;
        if !busy {
            if self.mic_hidden {
                self.mic_hidden = false;
                self.resync();
            }
            return;
        }
        // Only a sustained mic use hides us: dictation is short.
        self.mic_at = Some(self.now + MIC_HIDE_AFTER_MS);
    }

    fn raw_active(&self) -> bool {
        self.snapshot
            .as_ref()
            .map(|s| {
                let phase = s.get("phase").and_then(Value::as_str).unwrap_or("");
                phase == "live"
                    || phase == "connecting"
                    || s.get("working").and_then(Value::as_bool).unwrap_or(false)
                    || s.get("asking").and_then(Value::as_bool).unwrap_or(false)
            })
            .unwrap_or(false)
    }

    fn is_active(&self) -> bool {
        self.raw_active() || self.now < self.active_until
    }

    fn on_activity(&mut self) {
        let now = self.raw_active();
        if now == self.was_active {
            return;
        }
        self.was_active = now;
        self.active_at = None;
        if !now {
            // Talk ended: the bar lingers, then the mode decides.
            self.active_until = self.now + ACTIVE_LINGER_MS;
            self.active_at = Some(self.now + ACTIVE_LINGER_MS + 50);
        } else {
            self.active_until = 0;
        }
        self.resync();
    }

    /// Something that decides visibility changed: overlay and frames together.
    fn resync(&mut self) {
        self.sync_overlay();
        self.send_host_config(false);
    }

    fn refresh_active(&mut self) {
        self.sync_overlay();
        // Wallpaper never runs here, so its "active" flag is always false.
        self.send_host_config(false);
    }

    /// A screen agent (computer use) is working: the overlay yields.
    // shortcut: the JS polls agent.getState().phase every 600 ms; the host sets
    // the combined busy flag instead.
    pub fn set_agent_busy(&mut self, busy: bool) {
        if busy == self.ghost {
            return;
        }
        self.ghost = busy;
        self.send("overlay", "presence:ghost", json!({ "ghost": busy }));
        self.set_interactive(false);
    }

    // ── Overlay ────────────────────────────────────────────────────────

    fn ensure_overlay(&mut self) {
        if self.overlay_created {
            return;
        }
        self.overlay_created = true;
        self.overlay_loaded = false;
        self.overlay_on_screen = false;
        self.emit(json!({
            "kind": "overlay_create",
            "query": format!("?mode=presence&size={}", self.prefs.size),
            "title": "Fonix",
        }));
    }

    fn destroy_overlay(&mut self) {
        self.overlay_created = false;
        self.overlay_loaded = false;
        self.overlay_on_screen = false;
        self.hide_at = None;
        self.emit(json!({ "kind": "overlay_destroy" }));
    }

    fn overlay_position(&self, box_: &Value) -> Value {
        let width = box_.get("width").and_then(Value::as_i64).unwrap_or(0) as i32;
        let height = box_.get("height").and_then(Value::as_i64).unwrap_or(0) as i32;
        let area = self.work_area;
        let x = area.x as i64 + (area.width as i64 - width as i64) / 2;
        let box_rect = json!({ "x": x, "y": area.y, "width": width, "height": height });
        clamp_to_area(&box_rect, &area.to_json())
    }

    fn sync_overlay(&mut self) {
        let rest_visible = self.prefs.show == "always" && !(self.prefs.hide_in_calls && self.mic_hidden);
        // The user is on the floating UI (menu / card): do not vanish under them.
        let holding = self.overlay_on_screen && self.pointer_inside;
        let visible_now = self.is_active() || rest_visible || holding;
        let should = self.want_overlay
            && self.overlay_loaded
            && !self.screen.fullscreen
            && !self.system_locked
            && !self.suspended
            && visible_now;
        if !self.overlay_created {
            self.overlay_on_screen = false;
            return;
        }

        if should && !self.overlay_on_screen {
            self.hide_at = None;
            let box_ = overlay_box(&self.prefs.size);
            let pos = self.overlay_position(&box_);
            let bounds = json!({
                "x": pos.get("x").cloned().unwrap_or(json!(0)),
                "y": pos.get("y").cloned().unwrap_or(json!(0)),
                "width": box_.get("width").cloned().unwrap_or(json!(0)),
                "height": box_.get("height").cloned().unwrap_or(json!(0)),
            });
            self.emit(json!({ "kind": "overlay_show", "bounds": bounds }));
            self.overlay_on_screen = true;
            self.send("overlay", "presence:visible", json!({ "visible": true }));
            return;
        }

        if !should && self.overlay_on_screen {
            self.overlay_on_screen = false;
            // A hidden window never sends mouseleave: forget "mouse inside".
            self.pointer_inside = false;
            self.pointer_at = None;
            self.send("overlay", "presence:visible", json!({ "visible": false }));
            self.hide_at = Some(self.now + HIDE_ANIMATION_MS);
        }
    }

    fn after_overlay_change(&mut self) {
        self.send_host_config(false);
        self.broadcast_state();
    }

    fn place_overlay(&mut self) {
        if !self.overlay_created {
            return;
        }
        let box_ = overlay_box(&self.prefs.size);
        let pos = self.overlay_position(&box_);
        let bounds = json!({
            "x": pos.get("x").cloned().unwrap_or(json!(0)),
            "y": pos.get("y").cloned().unwrap_or(json!(0)),
            "width": box_.get("width").cloned().unwrap_or(json!(0)),
            "height": box_.get("height").cloned().unwrap_or(json!(0)),
        });
        self.emit(json!({ "kind": "overlay_place", "bounds": bounds }));
    }

    /// Display or resolution changed.
    pub fn on_displays_changed(&mut self) {
        if self.overlay_on_screen {
            self.place_overlay();
        }
    }

    fn send_host_config(&mut self, force: bool) {
        let want = self.host_ready
            && (self.overlay_on_screen || (self.want_overlay && !self.screen.fullscreen));
        if !force && want == self.frames_wanted {
            return;
        }
        self.frames_wanted = want;
        self.send("main", "presence:host-config", json!({ "frames": want }));
    }

    fn broadcast_state(&mut self) {
        let state = self.state();
        self.send("main", "presence:state", state.clone());
        self.send("overlay", "presence:state", state);
    }

    fn present_for_background(&mut self) {
        if !self.background || !self.host_ready || self.face_locked {
            return;
        }
        self.want_overlay = true;
        self.ensure_overlay();
        if !self.overlay_created {
            self.want_overlay = false;
            return;
        }
        self.sync_overlay();
        self.after_overlay_change();
    }

    fn destroy_all(&mut self) {
        self.want_overlay = false;
        self.background = false;
        self.mic_at = None;
        self.active_at = None;
        self.pointer_at = None;
        self.pointer_inside = false;
        self.set_agent_busy(false);
        self.destroy_overlay();
        self.pointer_at = None;
    }

    /// Background action for the timers the JS keeps with setTimeout:
    /// mic hide, active linger, pointer leave, overlay hide/destroy.
    pub fn tick(&mut self, now: i64) {
        self.now = now;
        if self.pointer_at.map(|at| now >= at).unwrap_or(false) {
            self.pointer_at = None;
            self.resync();
        }
        if self.mic_at.map(|at| now >= at).unwrap_or(false) {
            self.mic_at = None;
            if self.screen.mic {
                self.mic_hidden = true;
                self.resync();
            }
        }
        if self.active_at.map(|at| now >= at).unwrap_or(false) {
            self.active_at = None;
            self.resync();
        }
        if self.hide_at.map(|at| now >= at).unwrap_or(false) {
            self.hide_at = None;
            if !self.overlay_on_screen {
                self.emit(json!({ "kind": "overlay_hide" }));
            }
        }
        if self.destroy_at.map(|at| now >= at).unwrap_or(false) {
            self.destroy_at = None;
            if !self.prefs.enabled && !self.want_overlay {
                self.destroy_overlay();
            }
        }
    }

    // ── Disk ───────────────────────────────────────────────────────────

    fn save_prefs(&mut self) {
        if let Some(dir) = self.file.parent() {
            let _ = fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(&self.prefs.to_json()) {
            if let Err(err) = fs::write(&self.file, text) {
                eprintln!("[Presence] prefs not saved: {err}");
            }
        }
    }

    pub fn file_path(&self) -> &Path {
        &self.file
    }
}

fn load_prefs(file: &Path) -> Prefs {
    let Ok(text) = fs::read_to_string(file) else { return Prefs::default() };
    let Ok(raw) = serde_json::from_str::<Value>(&text) else { return Prefs::default() };
    let defaults = Prefs::default();
    // Old `position` is ignored (the place is fixed), and size / show /
    // hideInCalls are forced to the current values.
    Prefs {
        enabled: raw.get("enabled").and_then(Value::as_bool) == Some(true),
        size: defaults.size,
        wallpaper: raw.get("wallpaper").and_then(Value::as_bool) == Some(true),
        show: defaults.show,
        hide_in_calls: defaults.hide_in_calls,
    }
}

fn clamp01(value: Option<f64>) -> f64 {
    match value {
        Some(v) if v.is_finite() => v.clamp(0.0, 1.0),
        _ => 0.0,
    }
}
