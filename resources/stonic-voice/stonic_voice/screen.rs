//! Screen ke haath, dimagh ke tools ki shakal mein.
//!
//! Beta ka dimagh (agent.py — Claude) screen par wohi karta hai jo PowerShell ke
//! saath karta hai: khud. Koi doosra agent nahi jise kaam "diya" jaye — jo awaaz
//! baat kar rahi hai wohi screen dekhti hai, wohi click karti hai, aur beech mein
//! bolti bhi rehti hai. Ye file us ke haath (hands.rs) ko tools banati hai.
//!
//! Nishana teen tarah lagta hai (`aim`):
//!
//!     claude   Claude tasveer dekh kar pixel khud batata hai (`coordinate`).
//!     grid     Wohi, magar jagah tasveer par 0–1000 ke jaal mein — muft Gemini key
//!              wala dimagh (gemini_relay.rs). Gemini isi shakal par sikhaya gaya hai.
//!     uitars   Claude cheez ko lafzon mein batata hai (`target`), aur UI-TARS —
//!              ek chhota model jo sirf isi kaam par sikhaya gaya hai — us ki
//!              jagah dhoondta hai (aim.rs). Dimagh ek hi rehta hai; UI-TARS sirf
//!              us ki nishane wali aankh hai.
//!
//! Tools ke naam aur arguments wohi hain jo Anthropic ke computer tool ke hain
//! (screenshot, left_click, type, key, scroll, zoom…): Claude inhi par sikhaya
//! gaya hai.
//!
//! Ek qadam mein kai kaam: dimagh ek hi jawab mein click, type aur Enter bhej
//! sakta hai. Tasveer sirf aakhri kaam ke saath wapas jati hai — beech wale kaam
//! ruke baghair chalte hain aur har kaam ke baad "ab screen dekho" ka alag chakkar
//! nahi lagta.
//!
//! Rokna: user mouse hilaye to agla kaam nahi hota aur dimagh ko bataya jata hai
//! ke control user ne le liya; Stop / "ruk jao" / Esc chalta kaam wahin rok dete hain.
//! User bolna shuru kare to haath thehar jate hain (us ka jumla kaam badal sakta hai).
//!
//! Rust port of `screen.py`. Same public functions/types/behavior.
//!
//! `crate::hands` and `crate::aim` are ported separately. This file expects the
//! Python methods as async Rust methods on `Hands` (the single-thread dispatch
//! lives inside hands.rs):
//!
//!     Hands::available: bool                                (field)
//!     Hands::resume() / forget_cursor()                      (async)
//!     Hands::cancel()                                       (sync, any thread)
//!     Hands::capture(max_dim, quality, multiple) -> Result<Shot, HandsError>
//!     Hands::zoom(region, max_dim, quality) -> Result<Shot, HandsError>
//!     Hands::click(fx, fy, button, count, modifiers) -> Result<(), HandsError>
//!     Hands::move_to(fx, fy) -> Result<(), HandsError>
//!     Hands::drag(start, end, modifiers) -> Result<(), HandsError>
//!     Hands::scroll(direction, amount, at, modifiers) -> Result<(), HandsError>
//!     Hands::type_text(text) -> Result<(), HandsError>
//!     Hands::press(chords, repeat) -> Result<(), HandsError>
//!     Hands::wait(seconds) -> Result<(), HandsError>
//!     Hands::user_moved() -> Result<bool, HandsError>
//!
//! `claude_agent_sdk.tool` is represented by [`SdkTool`]: the SDK binding itself
//! happens when the crate is assembled.

use std::fmt;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use serde_json::{json, Map, Value};

use crate::aim::{AimError, Aimer};
use crate::config::ScreenLimits;
use crate::hands::{
    modifier_keys, mouse_taken, parse_keys, to_fraction, Hands, HandsError, Shot, MAX_KEY_REPEAT,
    MAX_SCROLL, MAX_WAIT_SECS,
};
use crate::host;

pub const SERVER: &str = "computer";
pub const PREFIX: &str = "mcp__computer__";
pub const AIMS: [&str; 3] = ["claude", "uitars", "grid"];
/// "grid" par har jagah is jaal mein: [0, 0] tasveer ka upar-baayan kona, [GRID, GRID] neeche-daayan.
pub const GRID: i32 = 1000;

/// tool -> (mouse ka button, kitni dafa, screen par dikhne wala lafz)
pub const CLICKS: [(&str, &str, i32, &str); 4] = [
    ("left_click", "left", 1, "Clicking"),
    ("right_click", "right", 1, "Right-clicking"),
    ("double_click", "left", 2, "Double-clicking"),
    ("triple_click", "left", 3, "Selecting"),
];

#[allow(dead_code)]
const LOOKS: [&str; 2] = ["screenshot", "zoom"];

/// Python `CLICKS.get(name)`.
fn click_info(name: &str) -> Option<(&'static str, i32, &'static str)> {
    CLICKS
        .iter()
        .find(|(tool, _, _, _)| *tool == name)
        .map(|(_, button, count, verb)| (*button, *count, *verb))
}

/// Is jawab mein dimagh ne screen dekhi hi nahi aur pixel de diya (pichhli baar ki yaad se).
const NOT_LOOKED: &str = "NOT DONE: you have not looked at the screen since they last spoke, and it may have changed. \
This is the screen right now — take the position from this picture and send the action again.";
const TOOK_MOUSE: &str = "NOT DONE: they moved the mouse themselves, so the controls are theirs again. Leave the screen alone now. \
Tell them in one short line where you stopped, and carry on only when they ask.";
const MOUSE_TAKEN: &str = "Fonix's other screen agent is using the mouse and keyboard right now (a task given from chat or from the phone), \
and two cannot drive at once. Tell them, and try again once that task has finished.";
const NOT_EXECUTED: &str = "Not executed: an earlier screen action in this step did not go through.";
const STOPPED: &str = "Stopped.";
/// User lagatar bolta rahe (ya mic shor ko awaaz samjhe) to bhi haath is se zyada nahi thehrte.
pub const HOLD_MAX_SECS: f64 = 20.0;

/// Dimagh ke chalte jawab ka wo hissa jo yahan chahiye (agent.py AgentBrain).
pub trait TurnView: Send + Sync {
    fn current_tool_id(&self) -> Option<String>;
    fn message_seq(&self) -> u64;
    fn later_tool_names(&self, tool_id: Option<&str>) -> Option<Vec<String>>;
}

/// Tool arguments: Python ka `dict[str, Any]`.
pub type Args = Map<String, Value>;

/// "Abhi kya ho raha hai" sunne wala. Python ka default `host.emit`.
pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

fn monotonic() -> f64 {
    static START: Lazy<Instant> = Lazy::new(Instant::now);
    START.elapsed().as_secs_f64()
}

fn clip(text: &str, limit: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= limit {
        text
    } else {
        let head: String = text.chars().take(limit.saturating_sub(1)).collect();
        format!("{}…", head.trim_end())
    }
}

/// Python `str(value)`.
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Python ki truthiness.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// Python `float(value)`.
fn as_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// Python `args.get(key) or default`, phir `float(...)`.
fn arg_number(args: &Args, key: &str, default: f64) -> Result<f64, CallError> {
    match args.get(key) {
        Some(value) if truthy(value) => as_number(value)
            .ok_or_else(|| CallError::Other(format!("{key} must be a number."))),
        _ => Ok(default),
    }
}

/// Python `int(args.get(key) or default)`.
fn arg_int(args: &Args, key: &str, default: i32) -> Result<i32, CallError> {
    Ok(arg_number(args, key, default as f64)? as i32)
}

/// Python `args.get(first) or args.get(second) or ""`.
fn arg_text(args: &Args, keys: &[&str]) -> String {
    for key in keys {
        if let Some(value) = args.get(*key) {
            if truthy(value) {
                return py_str(value);
            }
        }
    }
    String::new()
}

/// Python `str.capitalize()`.
fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str().to_lowercase()),
        None => String::new(),
    }
}

pub fn label_for(name: &str, args: &Args) -> String {
    let short = name.strip_prefix(PREFIX).unwrap_or(name);
    let target = clip(&arg_text(args, &["target", "start_target"]), 48);
    if short == "screenshot" {
        return "Looking at the screen".to_string();
    }
    if short == "zoom" {
        return "Looking closer".to_string();
    }
    if let Some((_, _, verb)) = click_info(short) {
        return format!("{verb} {target}").trim().to_string();
    }
    if short == "mouse_move" {
        return if target.is_empty() {
            "Moving the pointer".to_string()
        } else {
            format!("Pointing at {target}").trim().to_string()
        };
    }
    if short == "left_click_drag" {
        return format!("Dragging {target}").trim().to_string();
    }
    if short == "scroll" {
        let direction = {
            let value = arg_text(args, &["scroll_direction"]);
            if value.is_empty() {
                "down".to_string()
            } else {
                value
            }
        };
        return format!("Scrolling {}", clip(&direction, 8));
    }
    if short == "type" {
        return "Typing".to_string();
    }
    if short == "key" {
        return format!("Pressing {}", clip(&arg_text(args, &["text"]), 30))
            .trim()
            .to_string();
    }
    if short == "wait" {
        return "Waiting for the screen".to_string();
    }
    capitalize(&short.replace('_', " "))
}

// ── Tools ka naqsha ──────────────────────────────────────────────────────────

static HELD: LazyLock<Value> = LazyLock::new(|| {
    json!({"type": "string", "description": "Keys to hold meanwhile: shift, ctrl, alt or win (join with +)."})
});
static PIXEL: LazyLock<Value> = LazyLock::new(|| {
    json!({"type": "array", "items": {"type": "integer"}, "minItems": 2, "maxItems": 2})
});

fn held() -> Value {
    (*HELD).clone()
}

/// `{**_PIXEL, "description": description}`
fn pixel_with(description: String) -> Value {
    let mut value = (*PIXEL).clone();
    if let Value::Object(fields) = &mut value {
        fields.insert("description".to_string(), Value::String(description));
    }
    value
}

fn object(properties: Map<String, Value>, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required})
}

/// (naam, kaam, arguments) — chune hue nishane ke mutabiq.
pub fn tool_specs(aim: &str) -> Vec<(&'static str, String, Value)> {
    let pointing = aim == "claude" || aim == "grid";
    // Jagah ki zubaan: Claude pixel, Gemini 0–1000 ka jaal.
    let unit = if aim == "grid" {
        format!("on the 0-{GRID} grid over the latest screenshot")
    } else {
        "in pixels of the latest screenshot".to_string()
    };

    let (where_, what, need, start, start_need): (
        Map<String, Value>,
        Value,
        Vec<&'static str>,
        Map<String, Value>,
        Vec<&'static str>,
    ) = if pointing {
        (
            Map::from_iter([(
                "coordinate".to_string(),
                pixel_with(format!("[x, y] {unit}.")),
            )]),
            json!({"type": "string", "description": "What it is, in a few words (\"Save button\")."}),
            vec!["coordinate", "target"],
            Map::from_iter([(
                "start_coordinate".to_string(),
                pixel_with(format!("[x, y] where the drag begins, {unit}.")),
            )]),
            vec!["start_coordinate"],
        )
    } else {
        (
            Map::new(),
            json!({
                "type": "string",
                "description": "The one element, described so that it cannot be mistaken: what it is, its label or icon, and where it sits \
(\"the blue Save button at the bottom right of the Save As dialog\"). A pointing model finds it from these words alone."
            }),
            vec!["target"],
            Map::from_iter([(
                "start_target".to_string(),
                json!({"type": "string", "description": "The element where the drag begins, described the same way."}),
            )]),
            vec!["start_target"],
        )
    };

    let mut spot = where_.clone();
    spot.insert("target".to_string(), what);

    let mut screenshot = "See the screen as it is right now.".to_string();
    if aim == "grid" {
        screenshot.push_str(&format!(
            " Positions you give to the other screen tools are on a 0-{GRID} grid over this picture ([0, 0] top-left, [{GRID}, {GRID}] bottom-right)."
        ));
    } else if pointing {
        screenshot.push_str(" Positions you give to the other screen tools are pixels in this picture.");
    }

    let mut click_spot = spot.clone();
    click_spot.insert("text".to_string(), held());
    let mut drag_spot = start.clone();
    drag_spot.extend(spot.clone());
    drag_spot.insert("text".to_string(), held());
    let mut drag_need = start_need.clone();
    drag_need.extend(need.clone());

    let mut scroll = Map::new();
    scroll.insert(
        "scroll_direction".to_string(),
        json!({"type": "string", "enum": ["up", "down", "left", "right"]}),
    );
    scroll.insert(
        "scroll_amount".to_string(),
        json!({"type": "integer", "minimum": 1, "maximum": MAX_SCROLL, "description": "Wheel notches. 3 is about a third of a page."}),
    );
    scroll.extend(spot.clone());
    scroll.insert("text".to_string(), held());

    vec![
        ("screenshot", screenshot, object(Map::new(), &[])),
        (
            "zoom",
            "See one part of the screen enlarged, to read small text or tell icons apart.".to_string(),
            object(
                Map::from_iter([(
                    "region".to_string(),
                    json!({"type": "array", "items": {"type": "integer"}, "minItems": 4, "maxItems": 4,
                        "description": format!("[x0, y0, x1, y1]: two opposite corners, {unit}.")}),
                )]),
                &["region"],
            ),
        ),
        (
            "left_click",
            "Click something with the left mouse button.".to_string(),
            object(click_spot.clone(), &need),
        ),
        (
            "double_click",
            "Double-click something (open a file or folder, select a word).".to_string(),
            object(click_spot.clone(), &need),
        ),
        (
            "right_click",
            "Right-click something to open its menu.".to_string(),
            object(click_spot, &need),
        ),
        (
            "triple_click",
            "Triple-click something to select the whole line or paragraph.".to_string(),
            {
                let mut properties = spot.clone();
                properties.insert("text".to_string(), held());
                object(properties, &need)
            },
        ),
        (
            "mouse_move",
            "Move the pointer onto something without clicking (to reveal a tooltip or a hover menu).".to_string(),
            object(spot.clone(), &need),
        ),
        (
            "left_click_drag",
            "Press the left button on one thing, drag it to another and release.".to_string(),
            object(drag_spot, &drag_need),
        ),
        (
            "scroll",
            "Turn the mouse wheel. Name a place to scroll one particular list or panel.".to_string(),
            object(scroll, &["scroll_direction"]),
        ),
        (
            "type",
            "Type text where the cursor is, in any language. Click the field first. A new line in the text presses Enter.".to_string(),
            object(Map::from_iter([("text".to_string(), json!({"type": "string"}))]), &["text"]),
        ),
        (
            "key",
            "Press a key or a shortcut: \"Return\", \"Escape\", \"ctrl+s\", \"alt+Tab\", \"win\". Separate several presses with spaces (\"Down Down Return\").".to_string(),
            object(
                Map::from_iter([
                    ("text".to_string(), json!({"type": "string"})),
                    ("repeat".to_string(), json!({"type": "integer", "minimum": 1, "maximum": MAX_KEY_REPEAT})),
                ]),
                &["text"],
            ),
        ),
        (
            "wait",
            "Wait while the screen finishes something (an app opening, a page loading), then see it.".to_string(),
            object(
                Map::from_iter([(
                    "duration".to_string(),
                    json!({"type": "number", "minimum": 0.2, "maximum": MAX_WAIT_SECS, "description": "Seconds."}),
                )]),
                &["duration"],
            ),
        ),
    ]
}

pub fn tool_names(aim: &str) -> Vec<String> {
    tool_specs(aim)
        .into_iter()
        .map(|(name, _, _)| name.to_string())
        .collect()
}

// ── Haath + nishana + dimagh ka jor ──────────────────────────────────────────

/// Ek tool jaisa dimagh ka SDK use dekhta hai.
///
/// Python ka `claude_agent_sdk.tool(name, description, schema)(handler)` yahan
/// do hisson mein hai: ye struct tool hai, aur [`SdkTool::call`] handler hai.
#[derive(Debug, Clone)]
pub struct SdkTool {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

impl SdkTool {
    /// Python ka `handler(args)`: `ScreenTools` ke through chalao.
    pub async fn call(&self, screen: &mut ScreenTools, args: Args) -> Value {
        screen.call(&self.name, args).await
    }
}

/// Ek baat-cheet ke screen wale tools.
pub struct ScreenTools {
    pub aim: String,
    hands: Arc<Hands>,
    aimer: Option<Aimer>,
    limits: ScreenLimits,
    max_steps: i32,
    emit: Emit,
    turn: Option<Box<dyn TurnView>>,
    /// Aakhri poori tasveer ka naap jo dimagh ne dekhi: us ke pixel isi mein hain.
    view: Option<(u32, u32)>,
    /// is jawab mein screen ka kaam shuru ho chuka
    active: bool,
    step: i32,
    task: String,
    /// user ne mouse le liya: jab tak wo na bole, screen nahi chherni
    halt: bool,
    /// is jawab ka koi kaam nakaam hua: us ke baqi kaam nahi chalte
    broken_seq: Option<u64>,
    /// har "roko" par badalta hai
    epoch: u64,
    settle_at: f64,
    /// user bol raha hai: is waqt tak naya click / tehreer nahi
    hold_until: f64,
}

/// Ek tool call ki nakaami (Python ka exception chain).
#[derive(Debug)]
pub enum CallError {
    /// Dimagh ne dekhe baghair pixel bheja.
    NotLooked,
    /// Nishana na laga (aim.py `AimError`).
    Aim(AimError),
    /// Haath kaam na kar sake (hands.py `HandsError`).
    Hands(HandsError),
    /// User ne khud mouse hilaya.
    UserTookMouse,
    /// Stop / "ruk jao" / Esc.
    Stopped,
    /// Koi aur ghalti.
    Other(String),
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CallError::NotLooked => f.write_str("the screen was not looked at"),
            CallError::Aim(error) => write!(f, "{error}"),
            CallError::Hands(error) => write!(f, "{error}"),
            CallError::UserTookMouse => f.write_str("the user took the mouse"),
            CallError::Stopped => f.write_str(STOPPED),
            CallError::Other(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for CallError {}

impl From<HandsError> for CallError {
    fn from(error: HandsError) -> Self {
        CallError::Hands(error)
    }
}

impl From<AimError> for CallError {
    fn from(error: AimError) -> Self {
        CallError::Aim(error)
    }
}

impl ScreenTools {
    pub fn new(
        aim: &str,
        hands: Arc<Hands>,
        limits: ScreenLimits,
        aimer: Option<Aimer>,
        max_steps: i32,
    ) -> Result<Self, String> {
        if !AIMS.iter().any(|known| *known == aim) {
            return Err(format!("aim '{aim}' — {} mein se ek", AIMS.join(", ")));
        }
        Ok(Self {
            aim: aim.to_string(),
            hands,
            aimer,
            limits,
            max_steps,
            emit: Arc::new(host::emit),
            turn: None,
            view: None,
            active: false,
            step: 0,
            task: String::new(),
            halt: false,
            broken_seq: None,
            epoch: 0,
            settle_at: 0.0,
            hold_until: 0.0,
        })
    }

    /// Python ke `emit=host.emit` default ki jagah apna emit lagao.
    pub fn with_emit(mut self, emit: Emit) -> Self {
        self.emit = emit;
        self
    }

    // ── Dimagh ki taraf se ──────────────────────────────────────────────────

    pub fn bind(&mut self, turn: Box<dyn TurnView>) {
        self.turn = Some(turn);
    }

    pub fn sdk_tools(&self) -> Vec<SdkTool> {
        tool_specs(&self.aim)
            .into_iter()
            .map(|(name, description, schema)| self.sdk_tool(name, description, schema))
            .collect()
    }

    fn sdk_tool(&self, name: &str, description: String, schema: Value) -> SdkTool {
        SdkTool {
            name: name.to_string(),
            description,
            schema,
        }
    }

    /// User bola: mouse wala taala khula, aur ye jumla HUD par "kaam" ke taur par dikhta hai.
    pub fn user_spoke(&mut self, text: &str) {
        self.halt = false;
        if !text.trim().is_empty() {
            self.task = clip(text, 200);
        }
    }

    /// User bolna shuru kare to haath thehar jate hain, jaise insaan baat sunne ko rukta hai.
    ///
    /// Wo jo keh raha hai wo kaam rok ya badal sakta hai — is liye us ka jumla
    /// poora hone tak koi naya click ya tehreer nahi. Jumla pohnchte hi (agent_service.rs)
    /// kaam ya to wahin kat jata hai, ya (sirf "hmm / theek" ho to) haath khud chal parte hain.
    pub fn user_speaking(&mut self, speaking: bool) {
        let now = monotonic();
        if speaking {
            self.hold_until = now + HOLD_MAX_SECS;
        } else {
            self.hold_until = self
                .hold_until
                .min(now + self.limits.hold_after_ms as f64 / 1000.0);
        }
    }

    /// Chalta kaam roko (Stop, "ruk jao", Esc).
    pub fn stop(&mut self) {
        self.epoch += 1;
        self.hands.cancel();
    }

    pub fn turn_ended(&mut self, aborted: bool) {
        if self.active {
            let status = if aborted {
                "stopped"
            } else if self.halt {
                "interrupted"
            } else {
                "done"
            };
            self.notify("end", json!({"status": status, "steps": self.step}));
        }
        self.active = false;
        self.step = 0;
        self.view = None;
        self.broken_seq = None;
    }

    /// `cancel_hands=false`: haath (sab baat-cheeton ke shared) ko mat roko —
    /// sirf is ki apni ginti band. Us dimagh ke liye jis ne kabhi kaam shuru hi nahi kiya.
    pub async fn close(&mut self, cancel_hands: bool) {
        if cancel_hands {
            self.stop();
        } else {
            self.epoch += 1;
        }
        self.turn_ended(true);
        if let Some(aimer) = &self.aimer {
            aimer.close().await;
        }
    }

    // ── App ko khabar (HUD, glow, Fonix ki window ka hatna) ────────────────

    fn notify(&self, phase: &str, fields: Value) {
        let mut fields = match fields {
            Value::Object(fields) => fields,
            _ => Map::new(),
        };
        fields.insert("phase".to_string(), Value::String(phase.to_string()));
        // Python yahan exception pakadta hai; Rust ka emit closure ghalati nahi
        // deta (panic ko yahan nahi pakda jata).
        (self.emit.as_ref())("screen", Value::Object(fields));
    }

    // ── Nataij ──────────────────────────────────────────────────────────────

    fn result(text: impl Into<String>, shot: Option<&Shot>, is_error: bool) -> Value {
        let text: String = text.into();
        let mut content = vec![json!({"type": "text", "text": text})];
        if let Some(shot) = shot {
            content.push(json!({"type": "image", "data": shot.b64(), "mimeType": shot.mime}));
        }
        json!({"content": content, "is_error": is_error})
    }

    fn ok(text: impl Into<String>, shot: Option<&Shot>) -> Value {
        Self::result(text, shot, false)
    }

    fn fail(text: impl Into<String>, shot: Option<&Shot>) -> Value {
        Self::result(text, shot, true)
    }

    fn check(&self, epoch: u64) -> Result<(), CallError> {
        if epoch != self.epoch {
            return Err(CallError::Stopped);
        }
        Ok(())
    }

    fn acted(&mut self) {
        self.settle_at = monotonic() + self.limits.settle_ms as f64 / 1000.0;
    }

    async fn settled(&self) {
        let remaining = self.settle_at - monotonic();
        if remaining > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(remaining)).await;
        }
    }

    /// Ye is jawab ka aakhri screen wala kaam hai? Pata na chale to "haan" (tasveer bhej do).
    fn is_last(&self, tool_id: Option<&str>) -> bool {
        let later = self
            .turn
            .as_ref()
            .and_then(|turn| turn.later_tool_names(tool_id));
        match later {
            None => true,
            Some(names) => !names.iter().any(|name| name.starts_with(PREFIX)),
        }
    }

    // ── Ek tool call ────────────────────────────────────────────────────────

    pub async fn call(&mut self, name: &str, args: Args) -> Value {
        let tool_id = self
            .turn
            .as_ref()
            .and_then(|turn| turn.current_tool_id());
        let seq = self
            .turn
            .as_ref()
            .map(|turn| turn.message_seq())
            .unwrap_or(0);
        let epoch = self.epoch;
        if !self.hands.available {
            return Self::fail("Screen control works on Windows only.", None);
        }
        if self.halt {
            return Self::fail(TOOK_MOUSE, None);
        }
        if self.broken_seq == Some(seq) {
            return Self::fail(NOT_EXECUTED, None);
        }
        match self.perform(name, &args, tool_id.as_deref(), epoch).await {
            Ok(value) => value,
            Err(CallError::UserTookMouse) => {
                self.halt = true;
                self.broken_seq = Some(seq);
                log::info!("Screen: user ne mouse le liya — kaam ruka");
                Self::fail(TOOK_MOUSE, None)
            }
            Err(CallError::Stopped) => {
                log::info!("Screen: {name} roka gaya");
                Self::fail(STOPPED, None)
            }
            Err(CallError::NotLooked) => {
                // Naye jumle par dimagh aksar pichhli tasveer ki yaad se click bhejta
                // hai. Sirf "pehle dekho" kehne se ek poora chakkar zaya hota hai;
                // tasveer isi jawab ke saath de do.
                self.broken_seq = Some(seq);
                log::info!("Screen: {name} — dekhe baghair pixel aaya; taaza tasveer wapas");
                match self.look(epoch).await {
                    Ok(shot) => Self::fail(NOT_LOOKED, Some(&shot)),
                    Err(_) => Self::fail(STOPPED, None),
                }
            }
            Err(CallError::Aim(error)) => {
                self.broken_seq = Some(seq);
                log::warn!("Screen: nishana na laga ({}) — {error}", error.kind);
                Self::fail(format!("NOT DONE: {error}"), None)
            }
            Err(CallError::Hands(error)) => {
                self.broken_seq = Some(seq);
                log::info!("Screen: {name} nahi hua — {error}");
                Self::fail(format!("NOT DONE: {error}"), None)
            }
            Err(CallError::Other(error)) => {
                self.broken_seq = Some(seq);
                log::error!("Screen: {name} gir gaya");
                Self::fail(format!("NOT DONE: {name} failed ({error})."), None)
            }
        }
    }

    async fn perform(
        &mut self,
        name: &str,
        args: &Args,
        tool_id: Option<&str>,
        epoch: u64,
    ) -> Result<Value, CallError> {
        self.begin(epoch).await?;
        self.step += 1;
        self.notify(
            "step",
            json!({"step": self.step, "label": label_for(name, args)}),
        );
        if name == "screenshot" {
            let shot = self.look(epoch).await?;
            let text = if self.aim == "grid" {
                format!("The screen right now. Give positions on the 0-{GRID} grid over this picture.")
            } else {
                format!(
                    "The screen right now, {} by {} pixels.",
                    shot.width, shot.height
                )
            };
            return Ok(Self::ok(text, Some(&shot)));
        }
        if name == "zoom" {
            let shot = self.zoom(args, epoch).await?;
            return Ok(Self::ok(
                "That part of the screen, enlarged. Positions for the other tools still come from the full screenshot.",
                Some(&shot),
            ));
        }
        let done = self.act(name, args, epoch).await?;
        self.acted();
        if !self.is_last(tool_id) {
            tokio::time::sleep(Duration::from_secs_f64(
                self.limits.between_ms as f64 / 1000.0,
            ))
            .await;
            return Ok(Self::ok(done, None));
        }
        let shot = self.look(epoch).await?;
        Ok(Self::ok(format!("{done} The screen now:"), Some(&shot)))
    }

    async fn begin(&mut self, epoch: u64) -> Result<(), CallError> {
        // Pichhla "roko" yahan saaf hota hai — haathon ke apne thread par, taake
        // jo kaam abhi ruk raha hai wo pehle poora ruk le.
        self.hands.resume().await;
        self.check(epoch)?;
        if self.active {
            return Ok(());
        }
        self.active = true;
        self.step = 0;
        self.hands.forget_cursor().await;
        let aim = if self.aim == "grid" {
            "claude"
        } else {
            self.aim.as_str()
        };
        self.notify(
            "start",
            json!({"task": self.task.clone(), "max_steps": self.max_steps, "aim": aim}),
        );
        self.check(epoch)?;
        Ok(())
    }

    async fn look(&mut self, epoch: u64) -> Result<Shot, CallError> {
        self.settled().await;
        self.check(epoch)?;
        let shot = self
            .hands
            .capture(self.limits.max_dim, self.limits.jpeg_quality, 1)
            .await?;
        self.view = Some((shot.width, shot.height));
        Ok(shot)
    }

    async fn zoom(&self, args: &Args, epoch: u64) -> Result<Shot, CallError> {
        let Some((view_width, view_height)) = self.view else {
            return Err(CallError::Hands(HandsError::new(
                "Take a screenshot first: the region is given on the latest screenshot.",
            )));
        };
        let region = match args.get("region") {
            Some(Value::Array(items)) if items.len() == 4 => items,
            _ => {
                return Err(CallError::Hands(HandsError::new(
                    "region must be [x0, y0, x1, y1].",
                )))
            }
        };
        let (width, height) = if self.aim == "grid" {
            (GRID as f64, GRID as f64)
        } else {
            (view_width as f64, view_height as f64)
        };
        let mut corners = [0.0f64; 4];
        for (slot, value) in corners.iter_mut().zip(region) {
            *slot = as_number(value).ok_or_else(|| {
                CallError::Other(format!("region must be [x0, y0, x1, y1], not {value}."))
            })?;
        }
        let [x0, y0, x1, y1] = corners;
        let box_ = (
            x0.min(x1) / width,
            y0.min(y1) / height,
            x0.max(x1) / width,
            y0.max(y1) / height,
        );
        self.settled().await;
        self.check(epoch)?;
        self.hands
            .zoom(box_, self.limits.max_dim, 90)
            .await
            .map_err(CallError::Hands)
    }

    // ── Nishana ─────────────────────────────────────────────────────────────

    fn pixel(&self, args: &Args, key: &str) -> Result<(f64, f64), CallError> {
        let Some((width, height)) = self.view else {
            return Err(CallError::NotLooked);
        };
        let value = match args.get(key) {
            Some(Value::Array(items)) if items.len() == 2 => items,
            _ => {
                return Err(CallError::Hands(HandsError::new(format!(
                    "{key} must be [x, y]."
                ))))
            }
        };
        let x = as_number(&value[0])
            .ok_or_else(|| CallError::Other(format!("{key} must be [x, y].")))?;
        let y = as_number(&value[1])
            .ok_or_else(|| CallError::Other(format!("{key} must be [x, y].")))?;
        if self.aim == "grid" {
            if !(0.0..=GRID as f64).contains(&x) || !(0.0..=GRID as f64).contains(&y) {
                return Err(CallError::Hands(HandsError::new(format!(
                    "({}, {}) is off the grid: both numbers go from 0 to {GRID}.",
                    x as i32, y as i32
                ))));
            }
            return Ok(((x / GRID as f64).min(1.0), (y / GRID as f64).min(1.0)));
        }
        if !(0.0..width as f64).contains(&x) || !(0.0..height as f64).contains(&y) {
            return Err(CallError::Hands(HandsError::new(format!(
                "({}, {}) is outside the screenshot, which is {width} by {height} pixels.",
                x as i32, y as i32
            ))));
        }
        Ok(to_fraction(x, y, width, height))
    }

    /// UI-TARS se: ye cheez screen par abhi kahan hai.
    async fn find(&self, description: Option<&Value>, epoch: u64) -> Result<(f64, f64), CallError> {
        let words = description
            .map(py_str)
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if words.chars().count() < 3 {
            return Err(CallError::Hands(HandsError::new(
                "Describe the element to act on.",
            )));
        }
        let Some(aimer) = &self.aimer else {
            return Err(CallError::Aim(AimError::new(
                "Screen control is set to UI-TARS, but the pointing model is not set up.",
                "no_key",
            )));
        };
        self.settled().await;
        self.check(epoch)?;
        // Taaza tasveer: is jawab ke pichhle kaam ne screen badal di ho to bhi nishana abhi wali screen par lage.
        let shot = self
            .hands
            .capture(self.limits.aim_max_dim, self.limits.jpeg_quality, 28)
            .await?;
        let (x, y) = aimer.locate(&words, &shot).await.map_err(CallError::Aim)?;
        self.check(epoch)?;
        Ok(to_fraction(x as f64, y as f64, shot.width, shot.height))
    }

    async fn spot(
        &self,
        args: &Args,
        epoch: u64,
        start: bool,
    ) -> Result<(f64, f64), CallError> {
        if self.aim == "claude" || self.aim == "grid" {
            return self.pixel(args, if start { "start_coordinate" } else { "coordinate" });
        }
        self.find(
            args.get(if start { "start_target" } else { "target" }),
            epoch,
        )
        .await
    }

    /// Jagah, us tasveer ke pixel mein jo dimagh dekhta hai — taake wo agli tasveer par jaanch sake.
    fn where_(&self, spot: (f64, f64)) -> String {
        if self.aim == "grid" {
            return format!(
                "({}, {})",
                (spot.0 * GRID as f64) as i32,
                (spot.1 * GRID as f64) as i32
            );
        }
        let (width, height) = self.view.unwrap_or((
            self.limits.max_dim,
            (self.limits.max_dim as f64 * 9.0 / 16.0).round() as u32,
        ));
        format!(
            "({}, {})",
            (spot.0 * width as f64) as i32,
            (spot.1 * height as f64) as i32
        )
    }

    // ── Kaam ────────────────────────────────────────────────────────────────

    async fn act(&self, name: &str, args: &Args, epoch: u64) -> Result<String, CallError> {
        let hands = self.hands.as_ref();
        if name == "wait" {
            hands
                .wait(arg_number(args, "duration", 1.0)?)
                .await
                .map_err(CallError::Hands)?;
            return Ok("Waited.".to_string());
        }

        let held = if name == "type" || name == "key" {
            Vec::new()
        } else {
            modifier_keys(&arg_text(args, &["text"])).map_err(CallError::Hands)?
        };
        let told = self.aim == "uitars"; // UI-TARS ne jagah chuni: dimagh ko batao kahan

        if let Some((button, count, _verb)) = click_info(name) {
            let spot = self.spot(args, epoch, false).await?;
            self.guard(epoch).await?;
            hands
                .click(spot.0, spot.1, button, count, &held)
                .await
                .map_err(CallError::Hands)?;
            return Ok(if told {
                format!("Clicked at {}.", self.where_(spot))
            } else {
                "Clicked.".to_string()
            });
        }

        if name == "mouse_move" {
            let spot = self.spot(args, epoch, false).await?;
            self.guard(epoch).await?;
            hands
                .move_to(spot.0, spot.1)
                .await
                .map_err(CallError::Hands)?;
            return Ok(if told {
                format!("The pointer is at {}.", self.where_(spot))
            } else {
                "Moved.".to_string()
            });
        }

        if name == "left_click_drag" {
            let start = self.spot(args, epoch, true).await?;
            let end = self.spot(args, epoch, false).await?;
            self.guard(epoch).await?;
            hands
                .drag(start, end, &held)
                .await
                .map_err(CallError::Hands)?;
            return Ok(if told {
                format!(
                    "Dragged from {} to {}.",
                    self.where_(start),
                    self.where_(end)
                )
            } else {
                "Dragged.".to_string()
            });
        }

        if name == "scroll" {
            let direction = {
                let value = arg_text(args, &["scroll_direction"]);
                if value.is_empty() {
                    "down".to_string()
                } else {
                    value
                }
            };
            let direction = direction.to_lowercase();
            if !["up", "down", "left", "right"].contains(&direction.as_str()) {
                return Err(CallError::Hands(HandsError::new(
                    "scroll_direction must be up, down, left or right.",
                )));
            }
            let has_place = if self.aim == "claude" || self.aim == "grid" {
                args.get("coordinate").is_some_and(|value| truthy(value))
            } else {
                !arg_text(args, &["target"]).trim().is_empty()
            };
            let spot = if has_place {
                Some(self.spot(args, epoch, false).await?)
            } else {
                None
            };
            self.guard(epoch).await?;
            hands
                .scroll(&direction, arg_int(args, "scroll_amount", 3)?, spot, &held)
                .await
                .map_err(CallError::Hands)?;
            return Ok(format!("Scrolled {direction}."));
        }

        if name == "type" {
            let text = arg_text(args, &["text"]);
            if text.is_empty() {
                return Err(CallError::Hands(HandsError::new(
                    "There is no text to type.",
                )));
            }
            self.guard(epoch).await?;
            hands.type_text(&text).await.map_err(CallError::Hands)?;
            return Ok("Typed.".to_string());
        }

        if name == "key" {
            let chords = parse_keys(&arg_text(args, &["text"])).map_err(CallError::Hands)?;
            self.guard(epoch).await?;
            hands
                .press(chords, arg_int(args, "repeat", 1)?)
                .await
                .map_err(CallError::Hands)?;
            return Ok("Pressed.".to_string());
        }

        Err(CallError::Hands(HandsError::new(format!(
            "{name} is not a screen tool."
        ))))
    }

    /// Haath lagane se theek pehle: user bol to nahi raha, roka to nahi gaya, mouse user ke haath mein to nahi.
    async fn guard(&self, epoch: u64) -> Result<(), CallError> {
        while monotonic() < self.hold_until {
            self.check(epoch)?;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.check(epoch)?;
        if mouse_taken() {
            return Err(CallError::Hands(HandsError::new(MOUSE_TAKEN)));
        }
        if self.hands.user_moved().await.map_err(CallError::Hands)? {
            return Err(CallError::UserTookMouse);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_collapses_and_truncates() {
        assert_eq!(clip("  a   b \n c ", 10), "a b c");
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abc", 3), "abc");
    }

    #[test]
    fn labels_read_like_the_hud() {
        let mut args = Args::new();
        assert_eq!(
            label_for("mcp__computer__screenshot", &args),
            "Looking at the screen"
        );
        assert_eq!(label_for("mcp__computer__zoom", &args), "Looking closer");
        args.insert("target".to_string(), json!("Save button"));
        assert_eq!(
            label_for("mcp__computer__left_click", &args),
            "Clicking Save button"
        );
        assert_eq!(
            label_for("mcp__computer__mouse_move", &args),
            "Pointing at Save button"
        );
        assert_eq!(label_for("mcp__computer__type", &args), "Typing");
        assert_eq!(label_for("mcp__computer__key", &args), "Pressing");
        assert_eq!(label_for("mcp__computer__wait", &args), "Waiting for the screen");
        assert_eq!(label_for("mcp__computer__left_click_drag", &args), "Dragging Save button");
        assert_eq!(label_for("some_other_tool", &args), "Some other tool");
    }

    #[test]
    fn scroll_label_defaults_to_down() {
        let args = Args::new();
        assert_eq!(label_for("mcp__computer__scroll", &args), "Scrolling down");
        let mut args = Args::new();
        args.insert("scroll_direction".to_string(), json!("up"));
        assert_eq!(label_for("mcp__computer__scroll", &args), "Scrolling up");
    }

    #[test]
    fn tool_names_are_stable() {
        assert_eq!(
            tool_names("claude"),
            vec![
                "screenshot",
                "zoom",
                "left_click",
                "double_click",
                "right_click",
                "triple_click",
                "mouse_move",
                "left_click_drag",
                "scroll",
                "type",
                "key",
                "wait",
            ]
        );
        assert_eq!(tool_names("grid"), tool_names("uitars"));
    }

    #[test]
    fn grid_specs_speak_in_grid_units() {
        let specs = tool_specs("grid");
        let zoom = &specs[1].2;
        let description = zoom["properties"]["region"]["description"]
            .as_str()
            .unwrap();
        assert!(description.contains("0-1000 grid"));
        assert!(zoom["required"]
            .as_array()
            .unwrap()
            .contains(&json!("region")));
    }

    #[test]
    fn uitars_specs_ask_for_target_words() {
        let specs = tool_specs("uitars");
        let click = &specs[2].2;
        assert!(click["properties"].get("target").is_some());
        assert!(click["properties"].get("coordinate").is_none());
        assert!(click["required"].as_array().unwrap().contains(&json!("target")));
    }
}
