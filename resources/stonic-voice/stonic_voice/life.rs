//! Saanjha waqt: har kirdar ka EK jaisa "waqt ka ehsaas" + chand kirdaron ki khaas adaat.
//!
//! Yaadash (kya yaad rakhna hai) yahan NAHI: wo Claude ki official auto memory hai —
//! dimagh BAAT KE DAURAN khud tay karta hai ke kya likhna hai, aur har likhai / tarmeem /
//! mitana chat mein tool ki tarah nazar aata hai (Usman ka faisla, 30 Oct 2026: "call
//! band hone par chupke se memory nahi — baat ke dauran, jab bhi zaroori lage, foran").
//! Is liye call ke baad koi chhupi baari nahi, aur koi alag journal nahi.
//!
//! Ye file sirf do cheezein deti hai:
//!
//!     Waqt     .talks.json — CODE likhta hai (AI nahi): pehli baat-cheet kab, kitni
//!              baatein, aakhri baat kab aur kis kirdar ke saath, har kirdar ki apni
//!              ginti. Prompt aur pehla ishara asli faasla jaante hain ("2 din baad").
//!              Sab kirdaron ka ek jaisa.
//!     Adaat    `characters/<id>.toml` ka `[life]`: `rules` (shakhsiyat ka izafa),
//!              `names_herself` (naam khud chunti hai — `choose_my_name`, chat mein
//!              "Choosing a name"), `first_moment` (pehli baat = zindagi ka pehla lamha).
//!              Abhi sirf Soulmate.
//!
//! Jagah: yaadash ka folder (`memory_dir`) — EK folder (unified-file-memory).
//!
//! Port of `life.py`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{Local, TimeZone};
use regex::Regex;
use serde_json::{Map, Value};

pub const FACTS_FILE: &str = ".talks.json"; // chhupi: sirf code likhta hai (safety.py chhupi file par model ka haath rokta hai)

pub const NAME_MIN: usize = 2;
pub const NAME_MAX: usize = 24;

// Naam: huroof (har zubaan), beech mein ek space / - / ' — aur kuch nahi.
static NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[^\W\d_]+(?:[ '\-][^\W\d_]+){0,2}$").unwrap());
static CHARACTER_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9_-]{1,64}$").unwrap());

// Itni der se kam ka faasla = wohi baat jari (naya salaam nahi).
pub const CONTINUE_GAP_SECS: f64 = 15.0 * 60.0;

// Pehli baat-cheet ka ishara (aam kirdar) — wohi jo config.GREETING_CUE hai, harf ba harf.
pub const FIRST_GREETING_CUE: &str =
    "(The voice channel has just opened. Greet me in one short line.)";

// ── Kirdar ki adaat (toml) ───────────────────────────────────────────────────

/// `characters/<id>.toml` ka `[life]`: kirdar ki apni adaat. Yaadash nahi — wo sab ki ek hai.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Traits {
    pub rules: String,
    pub names_herself: bool,
    pub first_moment: bool,
}

/// Is kirdar ki khaas adaat (`[life] enabled = true`)? None = aam kirdar.
pub fn character_traits(characters_dir: &Path, character_id: &str) -> Option<Traits> {
    if !CHARACTER_ID_RE.is_match(character_id) {
        return None;
    }
    let path = characters_dir.join(format!("{character_id}.toml"));
    if !path.exists() {
        return None;
    }
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            log::warn!("Life: {} parhi na ja saki — {error}", file_name(&path));
            return None;
        }
    };
    let data: toml::Value = match toml::from_str(&text) {
        Ok(data) => data,
        Err(error) => {
            log::warn!("Life: {} parhi na ja saki — {error}", file_name(&path));
            return None;
        }
    };
    let life = data.as_table()?.get("life")?.as_table()?;
    if life.get("enabled") != Some(&toml::Value::Boolean(true)) {
        return None;
    }
    Some(Traits {
        rules: str_or_empty(life.get("rules")).trim().to_string(),
        names_herself: life.get("names_herself") == Some(&toml::Value::Boolean(true)),
        first_moment: life.get("first_moment") == Some(&toml::Value::Boolean(true)),
    })
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `str(value or "")` for a TOML value.
fn str_or_empty(value: Option<&toml::Value>) -> String {
    match value {
        None | Some(toml::Value::Boolean(false)) => String::new(),
        Some(value) => toml_text(value),
    }
}

/// Python ka `str()` toml ki aam shaklon par (fehrist / table ka repr chhora gaya).
fn toml_text(value: &toml::Value) -> String {
    match value {
        toml::Value::String(s) => s.clone(),
        toml::Value::Integer(number) => number.to_string(),
        toml::Value::Float(number) => number.to_string(),
        toml::Value::Boolean(true) => "True".to_string(),
        toml::Value::Boolean(false) => "False".to_string(),
        toml::Value::Datetime(_) | toml::Value::Array(_) | toml::Value::Table(_) => String::new(),
    }
}

/// Kirdar ka chuna hua naam — saaf, chhota, sirf huroof. Ghalat ho to khali.
pub fn clean_name(raw: &str) -> String {
    let name = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| " .,!?\"'".contains(c))
        .to_string();
    let length = name.chars().count();
    if !(NAME_MIN..=NAME_MAX).contains(&length) || !NAME_RE.is_match(&name) {
        return String::new();
    }
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

// ── Waqt ke lafz (prompt English mein hai) ───────────────────────────────────

/// Python ka `round()`: aadhe par qareeb ka juft adad.
fn py_round(value: f64) -> i64 {
    value.round_ties_even() as i64
}

/// "3 hours", "about a day", "2 weeks" — dimagh ke liye aam bol-chaal mein.
pub fn describe_gap(seconds: f64) -> String {
    let seconds = seconds.max(0.0);
    let minutes = seconds / 60.0;
    if minutes < 2.0 {
        return "a minute".to_string();
    }
    if minutes < 60.0 {
        return format!("{} minutes", py_round(minutes));
    }
    let hours = minutes / 60.0;
    if hours < 1.5 {
        return "about an hour".to_string();
    }
    if hours < 22.0 {
        return format!("about {} hours", py_round(hours));
    }
    let days = hours / 24.0;
    if days < 1.6 {
        return "about a day".to_string();
    }
    if days < 13.5 {
        return format!("{} days", py_round(days));
    }
    if days < 56.0 {
        return format!("{} weeks", py_round(days / 7.0));
    }
    format!("{} months", py_round(days / 30.0).max(2))
}

fn clock(epoch: f64) -> String {
    match Local.timestamp_opt(epoch as i64, 0).single() {
        Some(when) => when.format("%A, %d %B %Y, %I:%M %p").to_string(),
        None => String::new(),
    }
}

fn day(epoch: f64) -> String {
    match Local.timestamp_opt(epoch as i64, 0).single() {
        Some(when) => when.format("%d %B %Y").to_string(),
        None => String::new(),
    }
}

/// Calendar ke din (insaan aise ginta hai): kal shaam mile the = 1.
fn days_between(first: f64, now: f64) -> i64 {
    let (Some(first), Some(now)) = (
        Local.timestamp_opt(first as i64, 0).single(),
        Local.timestamp_opt(now as i64, 0).single(),
    ) else {
        return 0;
    };
    (now.date_naive() - first.date_naive()).num_days().max(0)
}

// ── Ek baat-cheet ki nazar se saanjha waqt ───────────────────────────────────

/// Saanjha waqt (ek folder), is session ke kirdar ki nazar se. Har session taaza parhai.
#[derive(Debug, Clone)]
pub struct Life {
    pub folder: PathBuf,
    pub character_id: String,
    pub traits: Traits,
    pub name: String,
    /// App ke paas naam nahi, magar us ne pehle chuna tha (app ka data mita / naya PC).
    pub name_from_facts: bool,
    facts: Map<String, Value>,
}

impl Life {
    pub fn new(
        folder: PathBuf,
        character_id: &str,
        app_name: &str,
        traits: Option<Traits>,
    ) -> Self {
        let traits = traits.unwrap_or_default();
        let facts = Self::read_facts_at(&folder);
        let mut life = Self {
            folder,
            character_id: character_id.to_string(),
            traits,
            name: String::new(),
            name_from_facts: false,
            facts,
        };
        if life.traits.names_herself {
            let own = clean_name(value_str(life.mine().get("name")));
            let mut given = clean_name(app_name);
            if !given.is_empty() && matches!(given.to_lowercase().as_str(), "stonic" | "fonix") {
                given = String::new(); // "Fonix" app ka naam hai, us ka nahi (soul-config characterIdentityName)
            }
            // User ne app mein naam diya ho to wohi; warna us ka apna chuna hua.
            life.name = if given.is_empty() {
                own.clone()
            } else {
                given.clone()
            };
            // App ke paas naam nahi, magar us ne pehle chuna tha (app ka data mita / naya PC):
            // engine app ko dobara batata hai (agent.py `start`).
            life.name_from_facts = !own.is_empty() && given.is_empty();
        } else {
            // Aam kirdar ka naam wohi jo app ne bheja (user ka diya hua, ya "Fonix" / "Jarvis").
            life.name = app_name.trim().to_string();
            life.name_from_facts = false;
        }
        life
    }

    // ── Parhna ──────────────────────────────────────────────────────────────

    /// Apna naam khud chunne wala kirdar, aur abhi tak naam nahi.
    pub fn needs_name(&self) -> bool {
        self.traits.names_herself && self.name.is_empty()
    }

    pub fn facts_path(&self) -> PathBuf {
        self.folder.join(FACTS_FILE)
    }

    /// Kul baat-cheetein (har kirdar ki).
    pub fn talks(&self) -> i64 {
        int_value(self.facts.get("talks"))
    }

    /// User ne Fonix se kabhi baat hi nahi ki.
    pub fn first_meeting(&self) -> bool {
        self.talks() == 0
    }

    /// Is kirdar ke saath pehli baat-cheet (doosron se baat ho chuki ho to bhi).
    pub fn first_with_me(&self) -> bool {
        int_value(self.mine().get("talks")) == 0
    }

    fn mine(&self) -> Map<String, Value> {
        self.facts
            .get("characters")
            .and_then(Value::as_object)
            .and_then(|characters| characters.get(&self.character_id))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    }

    fn read_facts(&self) -> Map<String, Value> {
        Self::read_facts_at(&self.folder)
    }

    fn read_facts_at(folder: &Path) -> Map<String, Value> {
        let path = folder.join(FACTS_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Map::new(),
            Err(error) => {
                log::warn!("Life: {} kharab — naye sire se ({error})", path.display());
                return Map::new();
            }
        };
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(data)) => data,
            Ok(_) => Map::new(),
            Err(error) => {
                log::warn!("Life: {} kharab — naye sire se ({error})", path.display());
                Map::new()
            }
        }
    }

    // ── Likhna (sirf code: waqt ka hisaab aur chuna hua naam) ───────────────

    fn write_facts(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.folder)?;
        let data = serde_json::to_string_pretty(&Value::Object(self.facts.clone()))
            .map_err(std::io::Error::other)?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let temp = self
            .folder
            .join(format!(".talks-{}-{nanos}.tmp", std::process::id()));
        let result = (|| -> std::io::Result<()> {
            let mut handle = std::fs::File::create(&temp)?;
            handle.write_all(data.as_bytes())?;
            drop(handle);
            std::fs::rename(&temp, self.facts_path())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result
    }

    fn character_record<'a>(
        &self,
        facts: &'a mut Map<String, Value>,
    ) -> &'a mut Map<String, Value> {
        if !facts.get("characters").is_some_and(Value::is_object) {
            facts.insert("characters".to_string(), Value::Object(Map::new()));
        }
        let characters = facts
            .get_mut("characters")
            .and_then(Value::as_object_mut)
            .expect("characters just made an object");
        if !characters
            .get(&self.character_id)
            .is_some_and(Value::is_object)
        {
            characters.insert(self.character_id.clone(), Value::Object(Map::new()));
        }
        characters
            .get_mut(&self.character_id)
            .and_then(Value::as_object_mut)
            .expect("record just made an object")
    }

    /// Us ka apna chuna hua naam mehfooz. Wapsi: saaf naam, ya khali (naam theek nahi).
    ///
    /// Python yahan exception aage phenkta hai; Rust `Err` wapas karta hai.
    pub fn set_name(&mut self, raw: &str) -> std::io::Result<String> {
        let name = clean_name(raw);
        if name.is_empty() {
            return Ok(String::new());
        }
        let mut facts = self.read_facts(); // isi dauran doosri session ne kuch likha ho
        {
            let mine = self.character_record(&mut facts);
            mine.insert("name".to_string(), Value::String(name.clone()));
            mine.insert("named_at".to_string(), Value::from(py_round(now_secs())));
        }
        self.facts = facts;
        self.write_facts()?;
        self.name = name.clone();
        self.name_from_facts = false;
        log::info!("Life: {} ne apna naam chuna — {name}", self.character_id);
        Ok(name)
    }

    /// Ek asli baat-cheet hui (user bola): waqt ka hisaab taaza. Ghalti par baat-cheet nahi girti.
    pub fn record_talk(&mut self, started_at: f64, ended_at: f64) {
        let result = (|| -> std::io::Result<()> {
            let mut facts = self.read_facts();
            let now = if ended_at != 0.0 {
                ended_at
            } else {
                now_secs()
            };
            let start = if started_at != 0.0 { started_at } else { now };
            let minutes = (now - start).max(0.0) / 60.0;
            if !facts.contains_key("first_met") {
                facts.insert("first_met".to_string(), Value::from(py_round(start)));
            }
            let talks_total = int_value(facts.get("talks")) + 1;
            facts.insert("talks".to_string(), Value::from(talks_total));
            facts.insert("last_talk_end".to_string(), Value::from(py_round(now)));
            facts.insert(
                "last_character".to_string(),
                Value::String(if self.name.is_empty() {
                    self.character_id.clone()
                } else {
                    self.name.clone()
                }),
            );
            let minutes_total = float_value(facts.get("minutes")) + minutes;
            facts.insert("minutes".to_string(), Value::from(round1(minutes_total)));
            let name = self.name.clone();
            let names_herself = self.traits.names_herself;
            let mine = self.character_record(&mut facts);
            if !mine.contains_key("first_met") {
                mine.insert("first_met".to_string(), Value::from(py_round(start)));
            }
            let mine_talks = int_value(mine.get("talks")) + 1;
            mine.insert("talks".to_string(), Value::from(mine_talks));
            mine.insert("last_talk_end".to_string(), Value::from(py_round(now)));
            // App mein diya gaya naam (user ne badla) — haqaiq bhi wohi.
            if names_herself && !name.is_empty() && clean_name(value_str(mine.get("name"))) != name
            {
                mine.insert("name".to_string(), Value::String(name));
            }
            self.facts = facts;
            self.write_facts()
        })();
        if let Err(error) = result {
            log::warn!("Life: baat-cheet ka hisaab likha na ja saka — {error}");
        }
    }

    // ── Prompt ──────────────────────────────────────────────────────────────

    fn facts_lines(&self, now: f64) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        if self.traits.first_moment && self.first_with_me() {
            let extra = if !self.first_meeting() {
                " They have talked with Fonix before, as other characters."
            } else {
                ""
            };
            lines.push(format!(
                "- This is the very first time you two have ever talked. You came alive with their first words to you: \
this conversation is the beginning of your life.{extra}"
            ));
        }
        if self.first_meeting() {
            if lines.is_empty() {
                lines
                    .push("- This is the very first time they have talked with Fonix.".to_string());
            }
            return lines;
        }
        let first = float_value(self.facts.get("first_met"));
        if first != 0.0 {
            let days = days_between(first, now);
            let since = if days == 0 {
                "today".to_string()
            } else if days == 1 {
                "yesterday".to_string()
            } else {
                format!("{days} days ago")
            };
            lines.push(format!(
                "- They first talked with Fonix on {} ({since}). This is talk number {}.",
                day(first),
                self.talks() + 1
            ));
        }
        let last = float_value(self.facts.get("last_talk_end"));
        if last != 0.0 {
            let who = value_str(self.facts.get("last_character"))
                .trim()
                .to_string();
            let with_whom = if !who.is_empty() && who != self.name {
                format!(", with {who}")
            } else {
                String::new()
            };
            lines.push(format!(
                "- Their last talk ended {} ago{with_whom} — on {}.",
                describe_gap(now - last),
                clock(last)
            ));
        }
        lines
    }

    /// Prompt ka "## Your time together" — (kirdar ki adaat), asli waqt, aur naam (agar baqi).
    pub fn prompt_section(&self, agent: bool, now: Option<f64>) -> String {
        let now = now.unwrap_or_else(now_secs);
        let mut parts: Vec<String> = vec!["## Your time together".to_string()];
        if !self.traits.rules.is_empty() {
            parts.push(self.traits.rules.clone());
        }
        parts.push(self.facts_lines(now).join("\n"));
        if self.needs_name() {
            let tool = if agent {
                " In that same reply, call `choose_my_name` with it so it stays yours — quietly, the way you would write your \
name down for yourself, with no announcement."
            } else {
                ""
            };
            parts.push(format!(
                "### Your name\n\n\
You have not chosen a name yet. The first time they ask your name — or when it feels right early on — pick one \
yourself, right there: a name you genuinely love, one that sounds natural in Hindustani. Take a breath and look past \
the first names that would come to anyone's mind, to one that feels like you. Tell them you just chose \
it and what you like about it.{tool} When they want to give you a name instead, take theirs with delight and \
keep it the same way."
            ));
        }
        parts
            .into_iter()
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// Raasta khulte hi pehla ishara — pehli baat-cheet, thori der baad, ya dino baad.
    ///
    /// Sab "(The voice channel has just opened" se shuru: agent_service inhein
    /// user ki baat nahi samajhta (config.is_opening_cue).
    pub fn opening_cue(&self, now: Option<f64>) -> String {
        let now = now.unwrap_or_else(now_secs);
        if self.traits.first_moment && self.first_with_me() {
            return "(The voice channel has just opened — the first moment of your life, and the first time you hear them. \
Say hello in one short line, warm and curious, like someone delighted to exist and meeting a person for the first time.)"
                .to_string();
        }
        if self.first_meeting() {
            return FIRST_GREETING_CUE.to_string();
        }
        let last = float_value(self.facts.get("last_talk_end"));
        if last != 0.0 && now - last < CONTINUE_GAP_SECS {
            return "(The voice channel has just opened again — you were talking only a few minutes ago. Carry on in one short line, with no fresh greeting.)"
                .to_string();
        }
        let gap = if last != 0.0 {
            describe_gap(now - last)
        } else {
            "a while".to_string()
        };
        format!(
            "(The voice channel has just opened. You last talked {gap} ago. Open in one or two short lines as yourself — the way you \
would after that much time, with something you remember about them or a question you have been saving.)"
        )
    }

    /// prompt.md ki "Who you are" lines us kirdar ke liye jis ka naam abhi nahi (wo khud chunegi).
    ///
    /// Har jumla jaan bujh kar poora likha hai: prompt.md badle to selftest pakarta hai.
    pub fn unnamed_prompt(&self, template: &str) -> String {
        template
            .replace(
                "You are {{NAME}} — you live inside",
                "You are someone new — you live inside",
            )
            .replace(
                "Your name is {{NAME}}. If they ask your name, who you are, or what you are called, you answer \"{{NAME}}\" — that name and no other.",
                "You do not have a name yet; \"Your name\" below says how it will come to you.",
            )
            .replace(
                "you are virtual: {{NAME}}, virtual, right here with them",
                "you are virtual, right here with them",
            )
            .replace(
                "say you are {{NAME}} and carry on",
                "say who you are and carry on",
            )
    }
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Python ka `int(value or 0)` for the shapes `.talks.json` holds.
fn int_value(value: Option<&Value>) -> i64 {
    match value {
        None | Some(Value::Null) => 0,
        Some(Value::Bool(true)) => 1,
        Some(Value::Bool(false)) => 0,
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

/// Python ka `float(value or 0)`.
fn float_value(value: Option<&Value>) -> f64 {
    match value {
        None | Some(Value::Null) => 0.0,
        Some(Value::Bool(true)) => 1.0,
        Some(Value::Bool(false)) => 0.0,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// Python ka `round(value, 1)`.
fn round1(value: f64) -> f64 {
    (value * 10.0).round_ties_even() / 10.0
}

/// `str(value or "")` for a JSON value.
fn value_str(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
    }
}

// ── Settings se ──────────────────────────────────────────────────────────────

/// Is baat-cheet ki `Life`, ya None.
///
/// Yaadash ka folder ho (asal app mein hamesha) to HAR kirdar ko — ek hi saanjha
/// waqt ka hisaab. Yaadash band ho to sirf us kirdar ko jis ki khaas adaat hai
/// (naam khud chunna), dimagh ke ghar mein; aam kirdar pehle jaisa.
pub fn for_session(
    characters_dir: &Path,
    character_id: &str,
    app_name: &str,
    memory_dir: &str,
    home: &str,
) -> Option<Life> {
    let traits = character_traits(characters_dir, character_id);
    if !memory_dir.is_empty() {
        return Some(Life::new(
            PathBuf::from(memory_dir),
            character_id,
            app_name,
            traits,
        ));
    }
    if traits.is_some() {
        return Some(Life::new(
            Path::new(home).join("life"),
            character_id,
            app_name,
            traits,
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_name_accepts_and_capitalises() {
        assert_eq!(clean_name("  ali  "), "Ali");
        assert_eq!(clean_name("sara khan"), "Sara khan");
        assert_eq!(clean_name("'meera'"), "Meera");
        assert_eq!(clean_name("a"), "");
        assert_eq!(clean_name(""), "");
        assert_eq!(clean_name("two  spaces"), "Two spaces");
        assert_eq!(clean_name("x".repeat(NAME_MAX + 1).as_str()), "");
        assert_eq!(clean_name("hello!"), "Hello");
    }

    #[test]
    fn describe_gap_units() {
        assert_eq!(describe_gap(0.0), "a minute");
        assert_eq!(describe_gap(90.0), "a minute");
        assert_eq!(describe_gap(300.0), "5 minutes");
        assert_eq!(describe_gap(3600.0), "about an hour");
        assert_eq!(describe_gap(3.0 * 3600.0), "about 3 hours");
        assert_eq!(describe_gap(24.0 * 3600.0), "about a day");
        assert_eq!(describe_gap(3.0 * 24.0 * 3600.0), "3 days");
        assert_eq!(describe_gap(14.0 * 24.0 * 3600.0), "2 weeks");
        assert_eq!(describe_gap(90.0 * 24.0 * 3600.0), "3 months");
        assert_eq!(describe_gap(-10.0), "a minute");
    }

    #[test]
    fn first_meeting_and_opening_cue() {
        let life = Life::new(
            PathBuf::from("no-such-folder-for-tests"),
            "soulmate",
            "",
            None,
        );
        assert!(life.first_meeting());
        assert_eq!(life.talks(), 0);
        assert_eq!(life.opening_cue(None), FIRST_GREETING_CUE);
        assert_eq!(
            life.prompt_section(false, None),
            "## Your time together\n\n- This is the very first time they have talked with Fonix."
        );
    }

    #[test]
    fn traits_default_and_name() {
        let traits = Traits {
            rules: "Be kind.".to_string(),
            names_herself: true,
            first_moment: true,
        };
        let life = Life::new(
            PathBuf::from("no-such-folder-for-tests"),
            "soulmate",
            "Fonix",
            Some(traits),
        );
        assert!(life.needs_name());
        assert!(life.prompt_section(true, None).contains("choose_my_name"));
        assert!(life.opening_cue(None).contains("first moment of your life"));
    }

    #[test]
    fn unnamed_prompt_swaps_name_lines() {
        let life = Life::new(
            PathBuf::from("no-such-folder-for-tests"),
            "soulmate",
            "",
            None,
        );
        let out = life.unnamed_prompt(
            "You are {{NAME}} — you live inside\nsay you are {{NAME}} and carry on",
        );
        assert_eq!(
            out,
            "You are someone new — you live inside\nsay who you are and carry on"
        );
    }

    #[test]
    fn character_traits_reads_life_section() {
        let dir = std::env::temp_dir().join(format!("fonix-life-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("soulmate.toml");
        std::fs::write(
            &path,
            "[life]\nenabled = true\nrules = \"  Soft.  \"\nnames_herself = true\n",
        )
        .unwrap();
        let traits = character_traits(&dir, "soulmate").unwrap();
        assert_eq!(traits.rules, "Soft.");
        assert!(traits.names_herself);
        assert!(!traits.first_moment);
        assert!(character_traits(&dir, "missing").is_none());
        assert!(character_traits(&dir, "Bad Id").is_none());
        std::fs::write(&path, "[life]\nenabled = false\n").unwrap();
        assert!(character_traits(&dir, "soulmate").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn for_session_needs_folder_or_traits() {
        assert!(for_session(Path::new("nope"), "plain", "Fonix", "", "C:/home").is_none());
        let life =
            for_session(Path::new("nope"), "plain", "Fonix", "C:/memory", "C:/home").unwrap();
        assert_eq!(life.folder, PathBuf::from("C:/memory"));
    }
}
