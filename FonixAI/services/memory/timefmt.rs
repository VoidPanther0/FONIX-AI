// Port of FONIX-GEN1/Fonix/services/memory/timefmt.js.
//
// Human time for the model ("3 weeks ago (12 Sep 2026)") and back
// ("tomorrow 17:00" -> a timestamp), with calendar-day counting.
// Not ported: the local timezone. JS Date uses the machine's zone; this module
// does all calendar math in UTC, so dates can differ by one day near midnight.

pub const DAY: i64 = 24 * 60 * 60 * 1000;
const MINUTE: i64 = 60 * 1000;
const HOUR: i64 = 60 * MINUTE;
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
pub const WEEKDAY_NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
const DEFAULT_HOUR: i64 = 9;
const MAX_AHEAD: i64 = 5 * 365 * DAY;

// ── Calendar math (UTC) ─────────────────────────────────────────────────────

fn floor_div(a: i64, b: i64) -> i64 {
    a.div_euclid(b)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn civil_of(ts: i64) -> (i64, i64, i64) {
    civil_from_days(floor_div(ts, DAY))
}

/// 0 = Sunday, like `Date.getDay()`.
pub fn weekday_index(ts: i64) -> usize {
    (floor_div(ts, DAY) + 4).rem_euclid(7) as usize
}

/// Midnight of that calendar day (UTC).
pub fn start_of_day(t: i64) -> i64 {
    floor_div(t, DAY) * DAY
}

/// Timestamp for a local date and clock time.
fn at(now: i64, days: i64, hour: i64, minute: i64) -> i64 {
    let (y, m, d) = civil_of(now);
    (days_from_civil(y, m, d + days) * DAY) + hour * HOUR + minute * MINUTE
}

/// "12 Sep 2026"
pub fn absolute_date(ts: i64) -> String {
    let (y, m, d) = civil_of(ts);
    let month = MONTHS.get((m - 1).max(0) as usize).copied().unwrap_or("Jan");
    format!("{d} {month} {y}")
}

/// "today" | "yesterday" | "3 days ago" | "2 weeks ago" | "5 months ago" |
/// "about a year ago" | "in 2 days"
pub fn relative_time(ts: i64, now: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let days = floor_div(start_of_day(now) - start_of_day(ts), DAY);
    if days == 0 {
        return "today".to_string();
    }
    if days == 1 {
        return "yesterday".to_string();
    }
    if days == -1 {
        return "tomorrow".to_string();
    }
    let abs = days.abs();
    let span = if abs < 14 {
        format!("{abs} days")
    } else if abs < 60 {
        format!("{} weeks", (abs as f64 / 7.0).round() as i64)
    } else if abs < 330 {
        format!("{} months", (abs as f64 / 30.0).round() as i64)
    } else if abs < 550 {
        "about a year".to_string()
    } else {
        format!("{} years", (abs as f64 / 365.0).round() as i64)
    };
    if days > 0 { format!("{span} ago") } else { format!("in {span}") }
}

/// "3 weeks ago (12 Sep 2026)" - recent things get no date.
pub fn when_text(ts: i64, now: i64) -> String {
    let rel = relative_time(ts, now);
    if rel.is_empty() {
        return String::new();
    }
    let days = floor_div(start_of_day(now) - start_of_day(ts), DAY).abs();
    if days < 7 { rel } else { format!("{rel} ({})", absolute_date(ts)) }
}

/// "17:00" | "5pm" | "5:30 pm" -> (hour, minute); a bare "5" is refused.
pub fn parse_clock(text: &str) -> Option<(i64, i64)> {
    let text = text.trim();
    let mut rest = text;
    let mut ampm: Option<&str> = None;
    for suffix in ["am", "pm"] {
        if let Some(stripped) = rest.strip_suffix(suffix) {
            ampm = Some(suffix);
            rest = stripped.trim_end();
            break;
        }
    }
    let mut parts = rest.split(':');
    let h_text = parts.next()?.trim();
    if h_text.is_empty() || !h_text.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut h: i64 = h_text.parse().ok()?;
    let m_text = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let m: i64 = match m_text {
        Some(t) => {
            let t = t.trim();
            if t.is_empty() || !t.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            t.parse().ok()?
        }
        None => 0,
    };
    if m_text.is_none() && ampm.is_none() {
        return None;
    }
    if let Some(meridiem) = ampm {
        if !(1..=12).contains(&h) {
            return None;
        }
        h = (h % 12) + if meridiem == "pm" { 12 } else { 0 };
    }
    if h > 23 || m > 59 { None } else { Some((h, m)) }
}

/// "kab" from the voice follow_up tool -> timestamp. Shapes:
///   "+10m" / "in 2h" / "+3d"
///   17:00 / 5pm           today, else tomorrow
///   today 17:00 / tomorrow 9am / fri 15:00
///   2026-10-12 / 2026-10-12 10:00
/// Returns None when unreadable or already past - never a guessed time.
pub fn parse_when(value: &str, now: i64) -> Option<i64> {
    let text = value.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    if text.is_empty() {
        return None;
    }
    let in_range = |ts: i64| if ts > now && ts <= now + MAX_AHEAD { Some(ts) } else { None };

    // Relative: "+10m", "in 2h", "+3d".
    let rel_body = text.strip_prefix('+').or_else(|| text.strip_prefix("in "));
    if let Some(body) = rel_body {
        let body = body.trim_start();
        let split = body.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(body.len());
        let (num, unit) = body.split_at(split);
        let unit = unit.trim();
        let unit_ms = match unit {
            "m" | "min" | "mins" | "minute" | "minutes" => Some(MINUTE),
            "h" | "hr" | "hrs" | "hour" | "hours" => Some(HOUR),
            "d" | "day" | "days" => Some(DAY),
            _ => None,
        };
        if let (Ok(n), Some(unit_ms)) = (num.parse::<f64>(), unit_ms) {
            if n.is_finite() && n >= 0.0 {
                return in_range(now + (n * unit_ms as f64).round() as i64);
            }
        }
        return None;
    }

    // Bare clock.
    if let Some((h, m)) = parse_clock(&text) {
        let today = at(now, 0, h, m);
        return in_range(if today > now { today } else { at(now, 1, h, m) });
    }

    // Named day, optionally with a clock.
    let first = text.split(' ').next().unwrap_or("");
    let named_prefix = ["today", "tomorrow", "sun", "mon", "tue", "wed", "thu", "fri", "sat"]
        .iter()
        .find(|p| first.starts_with(*p))
        .copied();
    if let Some(prefix) = named_prefix {
        let rest = text[first.len()..].trim();
        let rest = rest.strip_prefix("at ").unwrap_or(rest).trim();
        let (h, m) = if rest.is_empty() {
            (DEFAULT_HOUR, 0)
        } else {
            match parse_clock(rest) {
                Some(clock) => clock,
                None => return None,
            }
        };
        if prefix == "today" {
            let target = at(now, 0, h, m);
            return in_range(if rest.is_empty() { target.max(now + HOUR) } else { target });
        }
        if prefix == "tomorrow" {
            return in_range(at(now, 1, h, m));
        }
        let index = WEEKDAYS.iter().position(|d| *d == prefix)? as i64;
        let ahead = (index - weekday_index(now) as i64 + 7) % 7;
        let target = at(now, ahead, h, m);
        return in_range(if target > now { target } else { at(now, ahead + 7, h, m) });
    }

    // Dated: 2026-10-12 [10:00].
    let mut date_part = text.as_str();
    let mut clock_part = None;
    if let Some(pos) = text.find(&['t', ' '][..]) {
        date_part = &text[..pos];
        clock_part = Some(text[pos + 1..].trim());
    }
    let mut pieces = date_part.split('-');
    let (Some(y), Some(mo), Some(d), None) = (pieces.next(), pieces.next(), pieces.next(), pieces.next()) else {
        return None;
    };
    if y.len() != 4 || mo.len() != 2 || d.len() != 2
        || !y.chars().all(|c| c.is_ascii_digit())
        || !mo.chars().all(|c| c.is_ascii_digit())
        || !d.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let (Ok(y), Ok(mo), Ok(d)) = (y.parse::<i64>(), mo.parse::<i64>(), d.parse::<i64>()) else {
        return None;
    };
    let (h, m) = match clock_part {
        Some(c) => {
            let c = c.trim().strip_prefix("at ").unwrap_or(c.trim());
            match parse_clock(c) {
                Some(clock) => clock,
                None => return None,
            }
        }
        None => (DEFAULT_HOUR, 0),
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    in_range(days_from_civil(y, mo, d) * DAY + h * HOUR + m * MINUTE)
}

/// "5:00 PM"
pub fn clock_text(ts: i64) -> String {
    let day = floor_div(ts, DAY) * DAY;
    let ms = ts - day;
    let hour = floor_div(ms, HOUR) % 24;
    let minute = floor_div(ms - hour * HOUR, MINUTE) % 60;
    let hour12 = if hour % 12 == 0 { 12 } else { hour % 12 };
    let meridiem = if hour < 12 { "AM" } else { "PM" };
    format!("{hour12}:{minute:02} {meridiem}")
}

/// Upcoming time for the model: "in 10 minutes (3:45 PM)", "today at 5:00 PM",
/// "tomorrow at 9:00 AM", "on Fri 9 Oct 2026 at 5:00 PM".
pub fn due_text(ts: i64, now: i64) -> String {
    let clock = clock_text(ts);
    let diff = ts - now;
    if (0..90 * MINUTE).contains(&diff) {
        let mins = ((diff as f64 / MINUTE as f64).round() as i64).max(1);
        let unit = if mins == 1 { "minute" } else { "minutes" };
        return format!("in {mins} {unit} ({clock})");
    }
    let days = floor_div(start_of_day(ts) - start_of_day(now), DAY);
    if days == 0 {
        return format!("today at {clock}");
    }
    if days == 1 {
        return format!("tomorrow at {clock}");
    }
    let weekday = WEEKDAY_NAMES[weekday_index(ts)];
    format!("on {weekday} {} at {clock}", absolute_date(ts))
}
