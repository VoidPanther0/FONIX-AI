// Port of FONIX-GEN1/Fonix/services/media-finder.js.
// Finds songs and videos: YouTube page parsing, result collecting, ranking,
// "up next" ordering, and link parsing for the supported platforms.
// Fetching pages is not ported (no HTTP client in this crate); the finder
// reports that as unavailable while every pure step stays usable.

use std::collections::HashSet;

use serde_json::{json, Map, Value};

pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/132.0.0.0 Safari/537.36";
pub const YOUTUBE: &str = "https://www.youtube.com";
pub const UPLOADED_THIS_WEEK: &str = "EgIIAw%253D%253D";
pub const UPLOADED_THIS_MONTH: &str = "EgIIBA%253D%253D";
pub const MAX_ITEMS: usize = 10;

const INITIAL_DATA_MARKERS: [&str; 3] = ["var ytInitialData = ", "window[\"ytInitialData\"] = ", "ytInitialData = "];

fn as_text(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("")
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

fn number(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() { 0.0 } else { trimmed.parse::<f64>().unwrap_or(f64::NAN) }
        }
        Some(Value::Bool(true)) => 1.0,
        Some(Value::Bool(false)) | Some(Value::Null) | None => 0.0,
        _ => f64::NAN,
    }
}

/// YouTube's text node: a string, simpleText, content, or runs.
pub fn text(node: &Value) -> String {
    match node {
        Value::String(s) => s.clone(),
        Value::Object(map) => {
            if let Some(Value::String(simple)) = map.get("simpleText") {
                return simple.clone();
            }
            if let Some(Value::String(content)) = map.get("content") {
                return content.clone();
            }
            if let Some(Value::Array(runs)) = map.get("runs") {
                return runs
                    .iter()
                    .map(|run| as_text(run.get("text")).to_string())
                    .collect::<Vec<_>>()
                    .join("");
            }
            String::new()
        }
        _ => String::new(),
    }
}

/// Collapse whitespace, trim, cut to `max` characters.
pub fn clean(s: &str, max: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(max).collect()
}

/// "1:02:03" / "4:58" -> seconds. 0 when it is not a duration.
pub fn duration_seconds(label: &str) -> i64 {
    let text = label.trim();
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return 0;
    }
    if parts.iter().any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit())) {
        return 0;
    }
    if parts[0].len() > 2 || parts[1..].iter().any(|part| part.len() != 2) {
        return 0;
    }
    let values: Vec<i64> = parts.iter().map(|part| part.parse::<i64>().unwrap_or(0)).collect();
    if values.len() == 3 {
        values[0] * 3600 + values[1] * 60 + values[2]
    } else {
        values[0] * 60 + values[1]
    }
}

pub fn yt_thumb(id: &str) -> String {
    format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg")
}

pub fn yt_watch(id: &str) -> String {
    format!("{YOUTUBE}/watch?v={id}")
}

pub fn is_youtube_id(id: &str) -> bool {
    id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn yt_item(fields: &Value) -> Value {
    let id = as_text(fields.get("id"));
    let duration = as_text(fields.get("duration"));
    json!({
        "key": format!("youtube:{id}"),
        "platform": "youtube",
        "id": id,
        "title": if clean(as_text(fields.get("title")), 200).is_empty() { "YouTube video".to_string() } else { clean(as_text(fields.get("title")), 200) },
        "channel": clean(as_text(fields.get("channel")), 80),
        "duration": duration,
        "durationSec": duration_seconds(duration),
        "views": clean(as_text(fields.get("views")), 40),
        "published": clean(as_text(fields.get("published")), 40),
        "live": truthy(fields.get("live")),
        "verified": truthy(fields.get("verified")),
        "artist": truthy(fields.get("artist")),
        "thumbnail": yt_thumb(id),
        "pageUrl": yt_watch(id),
    })
}

/// The JSON object that starts at `start`, counting braces outside strings.
pub fn extract_json_object(src: &str, start: usize) -> Option<String> {
    let bytes = src.as_bytes();
    if bytes.get(start) != Some(&b'{') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for i in start..bytes.len() {
        let ch = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == b'\\' {
                escaped = true;
            } else if ch == b'"' {
                in_string = false;
            }
            continue;
        }
        if ch == b'"' {
            in_string = true;
        } else if ch == b'{' {
            depth += 1;
        } else if ch == b'}' {
            depth -= 1;
            if depth == 0 {
                return src.get(start..=i).map(str::to_string);
            }
        }
    }
    None
}

/// Pull and parse `ytInitialData` out of a YouTube page.
pub fn parse_initial_data(html: &str) -> Option<Value> {
    for marker in INITIAL_DATA_MARKERS {
        let Some(at) = html.find(marker) else { continue };
        let mut start = at + marker.len();
        while html.as_bytes().get(start) == Some(&b' ') {
            start += 1;
        }
        let Some(json_text) = extract_json_object(html, start) else { continue };
        if let Ok(parsed) = serde_json::from_str(&json_text) {
            return Some(parsed);
        }
    }
    None
}

fn skip_key(key: &str) -> bool {
    let lower = key.to_lowercase();
    if lower.starts_with("ad") || lower.starts_with("promoted") {
        return true;
    }
    [
        "adslot", "adlayout", "pyv", "reelshelf", "shortslockup", "reelitem", "playlistrenderer",
        "radiorenderer", "channelrenderer", "movierenderer",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn badge_flags(badges: &Value) -> (bool, bool, bool) {
    let mut verified = false;
    let mut artist = false;
    let mut live = false;
    if let Some(items) = badges.as_array() {
        for badge in items {
            let style = as_text(badge.get("metadataBadgeRenderer").and_then(|m| m.get("style")));
            if style.contains("VERIFIED_ARTIST") {
                artist = true;
            }
            if style.contains("VERIFIED") {
                verified = true;
            }
            if style.contains("LIVE") {
                live = true;
            }
        }
    }
    (verified, artist, live)
}

fn from_video_renderer(v: &Value) -> Option<Value> {
    let id = as_text(v.get("videoId"));
    if !is_youtube_id(&id) {
        return None;
    }
    let (owner_verified, owner_artist, _) = badge_flags(&v["ownerBadges"]);
    let (_, _, badge_live) = badge_flags(&v["badges"]);
    let overlays = serde_json::to_string(v.get("thumbnailOverlays").unwrap_or(&json!([]))).unwrap_or_default();
    let duration = text(&v["lengthText"]);
    let views = {
        let short = text(&v["shortViewCountText"]);
        if short.is_empty() { text(&v["viewCountText"]) } else { short }
    };
    let live = badge_live || overlays.contains("\"style\":\"LIVE\"") || (duration.is_empty() && views.to_lowercase().contains("watching"));
    let owner = text(&v["ownerText"]);
    let channel = if !owner.is_empty() {
        owner
    } else {
        let long = text(&v["longBylineText"]);
        if long.is_empty() { text(&v["shortBylineText"]) } else { long }
    };
    Some(yt_item(&json!({
        "id": id,
        "title": text(&v["title"]),
        "channel": channel,
        "duration": duration,
        "views": views,
        "published": text(&v["publishedTimeText"]),
        "live": live,
        "verified": owner_verified,
        "artist": owner_artist,
    })))
}

fn first_capture_duration(image: &str) -> String {
    let mut from = 0;
    while let Some(at) = image[from..].find("\"text\":\"") {
        let start = from + at + "\"text\":\"".len();
        let Some(end) = image[start..].find('"') else { break };
        let candidate = &image[start..start + end];
        if duration_seconds(candidate) > 0 {
            return candidate.to_string();
        }
        from = start + end;
    }
    String::new()
}

fn from_lockup(l: &Value) -> Option<Value> {
    if as_text(l.get("contentType")) != "LOCKUP_CONTENT_TYPE_VIDEO" {
        return None;
    }
    let id = as_text(l.get("contentId"));
    if !is_youtube_id(&id) {
        return None;
    }
    let meta = &l["metadata"]["lockupMetadataViewModel"];
    let rows = meta["metadata"]["contentMetadataViewModel"]["metadataRows"].as_array().cloned().unwrap_or_default();
    let parts: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            row["metadataParts"]
                .as_array()
                .map(|items| items.iter().map(|part| text(&part["text"])).filter(|t| !t.is_empty()).collect())
                .unwrap_or_default()
        })
        .collect();
    let flat: Vec<String> = parts.iter().flatten().cloned().collect();
    let image = serde_json::to_string(l.get("contentImage").unwrap_or(&json!({}))).unwrap_or_default();
    let duration = first_capture_duration(&image);
    let live = image.contains("\"text\":\"LIVE\"") || flat.iter().any(|part| part.to_lowercase().contains("watching"));
    let views = flat
        .iter()
        .find(|part| {
            let lower = part.to_lowercase();
            lower.contains("view") || lower.contains("watching")
        })
        .cloned()
        .unwrap_or_default();
    let published = flat
        .iter()
        .find(|part| {
            let lower = part.to_lowercase();
            lower.split(|c: char| !c.is_alphanumeric()).any(|word| word == "ago") || lower.contains("streamed")
        })
        .cloned()
        .unwrap_or_default();
    let metadata_text = serde_json::to_string(&meta["metadata"]).unwrap_or_default();
    Some(yt_item(&json!({
        "id": id,
        "title": text(&meta["title"]),
        "channel": parts.first().and_then(|p| p.first()).cloned().unwrap_or_default(),
        "duration": duration,
        "views": views,
        "published": published,
        "live": live,
        "verified": metadata_text.contains("VERIFIED"),
    })))
}

/// Every video node in a page tree, in page order, ads and shorts skipped.
// shortcut: serde_json maps iterate sorted, not in the page's key order, so
// collected order can differ from the JS; upgrade with preserve_order.
pub fn collect_videos(root: &Value, limit: usize) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    visit_videos(root, 0, limit, &mut out, &mut seen);
    out
}

fn visit_videos(node: &Value, depth: usize, limit: usize, out: &mut Vec<Value>, seen: &mut HashSet<String>) {
    if out.len() >= limit || depth > 60 {
        return;
    }
    match node {
        Value::Array(items) => {
            for child in items {
                visit_videos(child, depth + 1, limit, out, seen);
            }
        }
        Value::Object(map) => {
            let item = if let Some(v) = map.get("videoRenderer") {
                from_video_renderer(v)
            } else if let Some(v) = map.get("compactVideoRenderer") {
                from_video_renderer(v)
            } else if let Some(v) = map.get("lockupViewModel") {
                from_lockup(v)
            } else {
                None
            };
            if item.is_some()
                || map.contains_key("videoRenderer")
                || map.contains_key("compactVideoRenderer")
                || map.contains_key("lockupViewModel")
            {
                if let Some(item) = item {
                    let id = as_text(item.get("id")).to_string();
                    if seen.insert(id) {
                        out.push(item);
                    }
                }
                return;
            }
            for (key, child) in map {
                if skip_key(key) {
                    continue;
                }
                visit_videos(child, depth + 1, limit, out, seen);
            }
        }
        _ => {}
    }
}

fn stop_words() -> HashSet<&'static str> {
    [
        "the", "a", "an", "by", "of", "and", "ka", "ki", "ke", "ko", "se", "wala", "wali", "song", "songs",
        "gaana", "gana", "video", "play", "chalao", "please", "mujhe", "mere", "liye",
    ]
    .into_iter()
    .collect()
}

const VARIANTS: [&str; 20] = [
    "cover", "karaoke", "reaction", "slowed", "reverb", "lofi", "lo fi", "nightcore", "8d", "instrumental",
    "ringtone", "status", "remix", "mashup", "sped up", "tutorial", "piano", "guitar", "dance", "shorts",
];

fn fold_accent(ch: char) -> Option<char> {
    let base = match ch {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ǎ' => 'a',
        'ç' | 'ć' | 'č' | 'ĉ' | 'ċ' => 'c',
        'ď' | 'đ' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' | 'ħ' => 'h',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ǒ' | 'ǫ' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => 's',
        'ţ' | 'ť' | 'ŧ' | 'ț' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        _ => return None,
    };
    Some(base)
}

/// Lowercase, strip accents, keep letters/numbers/space, collapse.
// shortcut: NFKD is approximated (U+0300..U+036F removed, common Latin
// accents folded), upgrade with a unicode normalization crate.
pub fn normalize(s: &str) -> String {
    let lowered = s.to_lowercase();
    let mut stripped = String::with_capacity(lowered.len());
    for ch in lowered.chars() {
        if ('\u{0300}'..='\u{036f}').contains(&ch) {
            continue;
        }
        stripped.push(fold_accent(ch).unwrap_or(ch));
    }
    let mut out = String::with_capacity(stripped.len());
    for ch in stripped.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
        } else {
            out.push(' ');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn long_ok(query: &str) -> bool {
    const WORDS: [&str; 22] = [
        "mix", "playlist", "jukebox", "nonstop", "mashup", "album", "podcast", "episode", "movie", "lecture",
        "live", "compilation", "hour", "hours", "ghante", "naat", "qawwali", "bayan", "dars", "interview",
        "documentary", "full",
    ];
    let words: Vec<&str> = query.split(' ').collect();
    if words.iter().any(|word| WORDS.contains(word)) {
        return true;
    }
    words.windows(2).any(|pair| pair[0] == "non" && pair[1] == "stop")
}

/// Reorder YouTube's own ranking: only demote what the user did not ask for.
pub fn rank_for_play(query: &str, items: &[Value]) -> Vec<Value> {
    let q = normalize(query);
    let stops = stop_words();
    let tokens: Vec<String> = q
        .split(' ')
        .filter(|token| token.len() > 1 && !stops.contains(*token))
        .map(str::to_string)
        .collect();
    let mut scored: Vec<(f64, usize, Value)> = items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let title = normalize(as_text(item.get("title")));
            let channel = normalize(as_text(item.get("channel")));
            let hay = format!("{title} {channel}");
            let mut score = 100.0 - idx as f64 * 5.0;
            if !tokens.is_empty() {
                let hits = tokens.iter().filter(|token| hay.contains(token.as_str())).count();
                score += (hits as f64 / tokens.len() as f64) * 30.0;
            }
            if VARIANTS.iter().any(|variant| title.contains(*variant) && !q.contains(*variant)) {
                score -= 35.0;
            }
            if truthy(item.get("live")) && !q.split(' ').any(|word| word == "live") {
                score -= 60.0;
            }
            let duration = number(item.get("durationSec"));
            if duration > 15.0 * 60.0 && !long_ok(&q) {
                score -= 30.0;
            }
            if duration > 0.0 && duration < 60.0 {
                score -= 20.0;
            }
            if truthy(item.get("artist")) {
                score += 12.0;
            } else if truthy(item.get("verified")) {
                score += 5.0;
            }
            if title.split(' ').any(|word| word == "official") && !q.contains("official") {
                score += 6.0;
            }
            (score, idx, item.clone())
        })
        .collect();
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, item)| item).collect()
}

/// Up-next entries that make sense in the player.
pub fn usable_related(items: &[Value], exclude: &HashSet<String>) -> Vec<Value> {
    items
        .iter()
        .filter(|item| {
            let id = as_text(item.get("id"));
            let duration = number(item.get("durationSec"));
            !exclude.contains(id) && !truthy(item.get("live")) && !(duration > 0.0 && duration < 45.0)
        })
        .cloned()
        .collect()
}

fn generic_words() -> HashSet<&'static str> {
    let mut words = stop_words();
    for word in [
        "official", "video", "videos", "lyrical", "lyric", "lyrics", "audio", "full", "hd", "4k", "8k", "new",
        "latest", "music", "feat", "ft", "with", "from", "movie", "film", "version", "remastered", "remaster",
        "visualiser", "visualizer", "out", "now", "best", "top", "hits", "for", "you", "your", "this", "that",
        "in", "on", "to",
    ] {
        words.insert(word);
    }
    words
}

fn key_words(s: &str) -> Vec<String> {
    let generic = generic_words();
    normalize(s)
        .split(' ')
        .filter(|token| token.len() > 2 && !generic.contains(token) && !token.chars().all(|c| c.is_ascii_digit()))
        .map(str::to_string)
        .collect()
}

fn title_segments(title: &str) -> Vec<String> {
    let chars: Vec<char> = title.chars().collect();
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '|' || ch == '[' || ch == '(' {
            segments.push(std::mem::take(&mut current));
            i += 1;
            continue;
        }
        if ch.is_whitespace()
            && i + 2 < chars.len()
            && matches!(chars[i + 1], '|' | '-' | '–' | '—' | ':')
            && chars[i + 2].is_whitespace()
        {
            segments.push(std::mem::take(&mut current));
            i += 3;
            continue;
        }
        current.push(ch);
        i += 1;
    }
    segments.push(current);
    segments
}

/// The song's own name: the title part that is not the channel / artist.
pub fn song_key_words(title: &str, channel: &str) -> Vec<String> {
    let channel_words: HashSet<String> = key_words(channel).into_iter().collect();
    for words in title_segments(title).iter().map(|segment| key_words(segment)).filter(|words| !words.is_empty()) {
        let own = words.iter().filter(|word| !channel_words.contains(*word)).count();
        if own > 0 && own * 2 >= words.len() {
            return words;
        }
    }
    Vec::new()
}

/// "Up next" in three groups: matching, the rest, then other versions.
pub fn order_related(seed: &Value, pool: &[Value], versions: &HashSet<String>) -> Vec<Value> {
    let key = song_key_words(as_text(seed.get("title")), as_text(seed.get("channel")));
    let key_set: HashSet<String> = key.iter().cloned().collect();
    let seed_words: HashSet<String> = key_words(&format!("{} {}", as_text(seed.get("title")), as_text(seed.get("channel"))))
        .into_iter()
        .filter(|word| !key_set.contains(word))
        .collect();
    let seed_channel = normalize(as_text(seed.get("channel")));
    let duration = number(seed.get("durationSec"));
    let max_sec = if duration > 15.0 * 60.0 {
        f64::INFINITY
    } else if duration > 0.0 && duration < 10.0 * 60.0 {
        (12.0 * 60.0f64).max(duration * 3.0)
    } else {
        20.0 * 60.0
    };
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(as_text(seed.get("id")).to_string());
    let mut groups: [Vec<Value>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for item in pool {
        let id = as_text(item.get("id")).to_string();
        if !seen.insert(id.clone()) {
            continue;
        }
        if truthy(item.get("live")) {
            continue;
        }
        if number(item.get("durationSec")) > max_sec {
            continue;
        }
        let title_words: HashSet<String> = key_words(as_text(item.get("title"))).into_iter().collect();
        let is_version = versions.contains(&id) || (!key.is_empty() && key.iter().all(|word| title_words.contains(word)));
        let same_channel = !seed_channel.is_empty() && normalize(as_text(item.get("channel"))) == seed_channel;
        let connected = same_channel
            || key_words(&format!("{} {}", as_text(item.get("title")), as_text(item.get("channel"))))
                .iter()
                .any(|word| seed_words.contains(word));
        groups[if is_version { 2 } else if connected { 0 } else { 1 }].push(item.clone());
    }
    groups.into_iter().flatten().collect()
}

/// "What's playing": news first, at most one live stream, in third place.
pub fn order_latest(items: &[Value]) -> Vec<Value> {
    let recorded: Vec<&Value> = items.iter().filter(|item| !truthy(item.get("live"))).collect();
    let live: Vec<&Value> = items.iter().filter(|item| truthy(item.get("live"))).collect();
    let mut out: Vec<Value> = Vec::new();
    out.extend(recorded.iter().take(2).map(|item| (*item).clone()));
    out.extend(live.iter().take(1).map(|item| (*item).clone()));
    out.extend(recorded.iter().skip(2).map(|item| (*item).clone()));
    out.extend(live.iter().skip(1).map(|item| (*item).clone()));
    out
}

// ── links ──────────────────────────────────────────────────────────────────

pub const PLATFORM_NAMES: [(&str, &str); 6] = [
    ("youtube", "YouTube"),
    ("tiktok", "TikTok"),
    ("instagram", "Instagram"),
    ("facebook", "Facebook"),
    ("vimeo", "Vimeo"),
    ("dailymotion", "Dailymotion"),
];

pub fn platform_names() -> Value {
    let mut map = Map::new();
    for (id, name) in PLATFORM_NAMES {
        map.insert(id.to_string(), json!(name));
    }
    Value::Object(map)
}

pub fn platform_name(platform: &str) -> Option<&'static str> {
    PLATFORM_NAMES.iter().find(|(id, _)| *id == platform).map(|(_, name)| *name)
}

fn platform_hosts() -> [(&'static str, &'static [&'static str]); 6] {
    [
        ("youtube", &["youtube.com", "youtu.be", "youtube-nocookie.com"]),
        ("tiktok", &["tiktok.com"]),
        ("instagram", &["instagram.com"]),
        ("facebook", &["facebook.com", "fb.watch"]),
        ("vimeo", &["vimeo.com"]),
        ("dailymotion", &["dailymotion.com", "dai.ly"]),
    ]
}

fn host_matches(host: &str, domains: &[&str]) -> bool {
    domains.iter().any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
}

pub fn platform_of(host: &str) -> Option<&'static str> {
    for (platform, domains) in platform_hosts() {
        if host_matches(host, domains) {
            return Some(platform);
        }
    }
    None
}

pub struct ParsedUrl {
    pub protocol: String,
    pub hostname: String,
    pub pathname: String,
    pub search: Vec<(String, String)>,
}

impl ParsedUrl {
    pub fn search_param(&self, name: &str) -> Option<String> {
        self.search.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone())
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(text: &str, plus_as_space: bool) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'%' && i + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                out.push(high * 16 + low);
                i += 3;
                continue;
            }
        }
        if plus_as_space && byte == b'+' {
            out.push(b' ');
        } else {
            out.push(byte);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Enough of the WHATWG URL parser for the links Fonix plays.
pub fn parse_url(raw: &str) -> Option<ParsedUrl> {
    let text = raw.trim();
    let colon = text.find(':')?;
    let scheme = &text[..colon];
    if scheme.is_empty()
        || !scheme.chars().next()?.is_ascii_alphabetic()
        || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    let rest = text[colon + 1..].strip_prefix("//")?;
    let authority_end = rest.find(|c: char| c == '/' || c == '?' || c == '#').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let mut after = &rest[authority_end..];
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host_port = authority;
    let host = if host_port.starts_with('[') {
        host_port.find(']').map(|end| &host_port[..=end]).unwrap_or(host_port)
    } else {
        match host_port.rsplit_once(':') {
            Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
            _ => host_port,
        }
    };
    if host.is_empty() {
        return None;
    }
    // Fragment is never used below.
    if let Some(hash) = after.find('#') {
        after = &after[..hash];
    }
    let (path, query) = match after.find('?') {
        Some(at) => (&after[..at], &after[at + 1..]),
        None => (after, ""),
    };
    let pathname = if path.is_empty() { "/".to_string() } else { path.to_string() };
    let mut search = Vec::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        search.push((percent_decode(key, true), percent_decode(value, true)));
    }
    Some(ParsedUrl {
        protocol: format!("{}:", scheme.to_ascii_lowercase()),
        hostname: host.to_ascii_lowercase(),
        pathname,
        search,
    })
}

pub fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        let keep = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')');
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn strip_host_prefix(host: &str) -> String {
    for prefix in ["www.", "m.", "music."] {
        if let Some(rest) = host.strip_prefix(prefix) {
            return rest.to_string();
        }
    }
    host.to_string()
}

fn capture_digits(text: &str, min: usize, max: usize) -> Option<String> {
    let digits: String = text.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() >= min && digits.len() <= max { Some(digits) } else { None }
}

fn capture_word_chars(text: &str, min: usize, max: usize) -> Option<String> {
    let word: String = text
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if word.len() >= min && word.len() <= max { Some(word) } else { None }
}

/// Any link -> { platform, id, pageUrl, embedUrl? } or None.
pub fn parse_link(raw: &str) -> Option<Value> {
    let url = parse_url(raw)?;
    if url.protocol != "https:" && url.protocol != "http:" {
        return None;
    }
    let host = strip_host_prefix(&url.hostname);
    let platform = platform_of(&host)?;
    let path = url.pathname.as_str();
    match platform {
        "youtube" => {
            let id = if host == "youtu.be" {
                path.split('/').nth(1).unwrap_or("").to_string()
            } else {
                let from_query = url.search_param("v").unwrap_or_default();
                if !from_query.is_empty() {
                    from_query
                } else {
                    let rest = path.strip_prefix('/')?;
                    let mut parts = rest.splitn(2, '/');
                    let kind = parts.next().unwrap_or("");
                    if matches!(kind, "embed" | "shorts" | "live" | "v") {
                        capture_word_chars(parts.next().unwrap_or(""), 11, 11).unwrap_or_default()
                    } else {
                        String::new()
                    }
                }
            };
            if !is_youtube_id(&id) {
                return None;
            }
            Some(json!({ "platform": platform, "id": id, "pageUrl": yt_watch(&id) }))
        }
        "tiktok" => {
            let id = find_after(path, "/video/").and_then(|rest| capture_digits(rest, 8, 25))
                .or_else(|| find_after(path, "/embed/v2/").and_then(|rest| capture_digits(rest, 8, 25)))
                .or_else(|| find_after(path, "/player/v1/").and_then(|rest| capture_digits(rest, 8, 25)))?;
            Some(json!({
                "platform": platform,
                "id": id,
                "pageUrl": format!("https://www.tiktok.com{}", path.split('?').next().unwrap_or(path)),
                "embedUrl": format!("https://www.tiktok.com/player/v1/{id}?autoplay=1&rel=0&music_info=1&description=1"),
            }))
        }
        "instagram" => {
            let rest = path.strip_prefix('/')?;
            let mut parts = rest.splitn(2, '/');
            let kind = parts.next().unwrap_or("");
            if !matches!(kind, "reel" | "reels" | "p" | "tv") {
                return None;
            }
            let id = capture_word_chars(parts.next().unwrap_or(""), 5, 40)?;
            let kind = if kind == "reels" { "reel" } else { kind };
            Some(json!({
                "platform": platform,
                "id": id,
                "pageUrl": format!("https://www.instagram.com/{kind}/{id}/"),
                "embedUrl": format!("https://www.instagram.com/{kind}/{id}/embed/"),
            }))
        }
        "facebook" => {
            let is_video = path.contains("/videos/")
                || path.contains("/watch")
                || path.contains("/reel/")
                || path.contains("/share/v/")
                || path.contains("/share/r/")
                || host == "fb.watch";
            if !is_video {
                return None;
            }
            let v = url.search_param("v").filter(|value| !value.is_empty());
            let page_url = format!(
                "https://{}{}{}",
                url.hostname,
                path,
                v.map(|value| format!("?v={value}")).unwrap_or_default()
            );
            Some(json!({
                "platform": platform,
                "id": page_url,
                "pageUrl": page_url,
                "embedUrl": format!("https://www.facebook.com/plugins/video.php?href={}&show_text=false&autoplay=true&width=1280", encode_uri_component(&page_url)),
            }))
        }
        "vimeo" => {
            let id = vimeo_id(path)?;
            Some(json!({
                "platform": platform,
                "id": id,
                "pageUrl": format!("https://vimeo.com/{id}"),
                "embedUrl": format!("https://player.vimeo.com/video/{id}?autoplay=1"),
            }))
        }
        "dailymotion" => {
            let id = if host == "dai.ly" {
                path.split('/').nth(1).unwrap_or("").to_string()
            } else {
                find_after(path, "/video/")
                    .and_then(|rest| {
                        let word: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
                        if (5..=12).contains(&word.len()) { Some(word) } else { None }
                    })
                    .unwrap_or_default()
            };
            if id.is_empty() {
                return None;
            }
            Some(json!({
                "platform": platform,
                "id": id,
                "pageUrl": format!("https://www.dailymotion.com/video/{id}"),
                "embedUrl": format!("https://www.dailymotion.com/embed/video/{id}?autoplay=1"),
            }))
        }
        _ => None,
    }
}

fn find_after<'a>(text: &'a str, needle: &str) -> Option<&'a str> {
    text.find(needle).map(|at| &text[at + needle.len()..])
}

fn vimeo_id(path: &str) -> Option<String> {
    for (at, _) in path.match_indices('/') {
        let rest = &path[at + 1..];
        let rest = rest.strip_prefix("video/").unwrap_or(rest);
        if let Some(id) = capture_digits(rest, 5, 12) {
            let after = &rest[id.len()..];
            if after.is_empty() || after.starts_with('/') {
                return Some(id);
            }
        }
    }
    None
}

const HTML_NAMED: [(&str, &str); 6] = [
    ("&amp;", "&"),
    ("&lt;", "<"),
    ("&gt;", ">"),
    ("&quot;", "\""),
    ("&nbsp;", " "),
    ("&apos;", "'"),
];

fn safe_char(code: u32) -> Option<char> {
    if code > 0 && code < 0x110000 {
        char::from_u32(code)
    } else {
        None
    }
}

/// Decode the entities YouTube and DuckDuckGo pages use.
pub fn decode_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        if let Some((next, consumed)) = decode_entity(tail) {
            out.push(next);
            rest = &tail[consumed..];
        } else {
            out.push('&');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

fn decode_entity(text: &str) -> Option<(char, usize)> {
    if let Some(hex) = text.strip_prefix("&#x").or_else(|| text.strip_prefix("&#X")) {
        let digits: String = hex.chars().take_while(|c| c.is_ascii_hexdigit()).take(6).collect();
        if digits.is_empty() || !hex[digits.len()..].starts_with(';') {
            return None;
        }
        let code = u32::from_str_radix(&digits, 16).ok()?;
        return safe_char(code).map(|ch| (ch, 3 + digits.len() + 1));
    }
    if let Some(dec) = text.strip_prefix("&#") {
        let digits: String = dec.chars().take_while(|c| c.is_ascii_digit()).take(7).collect();
        if digits.is_empty() || !dec[digits.len()..].starts_with(';') {
            return None;
        }
        let code = digits.parse::<u32>().ok()?;
        return safe_char(code).map(|ch| (ch, 2 + digits.len() + 1));
    }
    for (entity, value) in HTML_NAMED {
        if text.starts_with(entity) {
            return value.chars().next().map(|ch| (ch, entity.len()));
        }
    }
    None
}

/// "Arham on TikTok: caption … | TikTok" -> "caption …".
pub fn social_title(raw: &str) -> String {
    let mut title = clean(raw, 300);
    // trailing "| TikTok" / "- Instagram"
    let trimmed = title.trim_end().to_string();
    for name in ["TikTok", "Instagram"] {
        if trimmed.len() >= name.len() && trimmed.is_char_boundary(trimmed.len() - name.len())
            && trimmed[trimmed.len() - name.len()..].eq_ignore_ascii_case(name)
        {
            let before = trimmed[..trimmed.len() - name.len()].trim_end();
            if let Some(last) = before.chars().last() {
                if matches!(last, '|' | '-' | '–') {
                    title = before[..before.len() - last.len_utf8()].trim_end().to_string();
                    break;
                }
            }
        }
    }
    // leading "<something> on TikTok: "
    for name in ["TikTok", "Instagram"] {
        if let Some(rest) = strip_on_prefix(&title, name) {
            title = rest;
            break;
        }
    }
    // surrounding quotes
    let chars: Vec<char> = title.chars().collect();
    if chars.len() >= 2
        && matches!(chars[0], '"' | '“')
        && matches!(chars[chars.len() - 1], '"' | '”')
    {
        title = chars[1..chars.len() - 1].iter().collect();
    }
    clean(&title, 140)
}

fn strip_on_prefix(title: &str, platform: &str) -> Option<String> {
    let lower = title.to_lowercase();
    // Byte offsets only line up when lowercasing kept the length.
    if lower.len() != title.len() {
        return None;
    }
    let mut from = 0;
    while let Some(at) = lower[from..].find(" on ") {
        let pos = from + at;
        let after = &title[pos + 4..];
        if after.get(..platform.len()).map(|head| head.eq_ignore_ascii_case(platform)).unwrap_or(false) {
            let tail = after[platform.len()..].trim_start();
            if let Some(rest) = tail.strip_prefix(':') {
                if pos > 0 && pos <= 60 {
                    return Some(rest.trim_start().to_string());
                }
            }
        }
        from = pos + 1;
    }
    None
}

fn frame_item(link: &Value, extra: &Value) -> Value {
    let platform = as_text(link.get("platform"));
    let id = as_text(link.get("id"));
    let fallback = format!("{} video", platform_name(platform).unwrap_or("Video"));
    let title = clean(as_text(extra.get("title")), 200);
    let mut item = json!({
        "key": format!("{platform}:{id}"),
        "platform": platform,
        "id": id,
        "title": if title.is_empty() { fallback } else { title },
        "channel": clean(as_text(extra.get("channel")), 80),
        "duration": "",
        "durationSec": 0,
        "views": "",
        "published": "",
        "live": false,
        "verified": false,
        "artist": false,
        "thumbnail": as_text(extra.get("thumbnail")),
        "pageUrl": link.get("pageUrl").cloned().unwrap_or(Value::Null),
    });
    if let Some(embed) = link.get("embedUrl") {
        item["embedUrl"] = embed.clone();
    }
    item
}

/// Links that may open in the user's own browser: only the known platforms.
pub fn is_allowed_external(raw: &str) -> bool {
    match parse_url(raw) {
        Some(url) => url.protocol == "https:" && platform_of(&strip_host_prefix(&url.hostname)).is_some(),
        None => false,
    }
}

pub const EMBED_ORIGINS: [&str; 6] = [
    "https://www.youtube.com",
    "https://www.tiktok.com",
    "https://www.instagram.com",
    "https://www.facebook.com",
    "https://player.vimeo.com",
    "https://www.dailymotion.com",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaError {
    pub code: &'static str,
    pub message: String,
}

impl MediaError {
    fn unavailable(what: &str) -> Self {
        Self {
            code: "UNAVAILABLE",
            message: format!("{what} is not available in this build (no network client)."),
        }
    }
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

/// The finder's network side is unavailable; the parsing and ranking helpers
/// above are the ported part.
#[derive(Default)]
pub struct MediaFinder {
    _private: (),
}

impl MediaFinder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn find(&self, request: &Value) -> Result<Value, MediaError> {
        let query = clean(as_text(request.get("query")), 200);
        let url = as_text(request.get("url"));
        if !url.is_empty() {
            if parse_link(url).is_none() {
                return Err(MediaError {
                    code: "UNSUPPORTED_LINK",
                    message: "This link is not a video link Fonix can play (YouTube, TikTok, Instagram, Facebook, Vimeo, Dailymotion).".to_string(),
                });
            }
            return Err(MediaError::unavailable("opening a video"));
        }
        if query.is_empty() {
            return Err(MediaError {
                code: "EMPTY_QUERY",
                message: "Tell me what to play — a song, a video, or a person or topic.".to_string(),
            });
        }
        Err(MediaError::unavailable("searching YouTube"))
    }

    /// A failed up-next lookup is an empty list in the JS, so it stays one.
    pub fn related(&self, _id: &str, _options: &Value) -> Vec<Value> {
        Vec::new()
    }

    pub fn search_youtube(&self, _query: &str, _filter: &str, _limit: usize) -> Result<Vec<Value>, MediaError> {
        Err(MediaError::unavailable("searching YouTube"))
    }

    pub fn parse_link(&self, raw: &str) -> Option<Value> {
        parse_link(raw)
    }
}

pub fn create_media_finder() -> MediaFinder {
    MediaFinder::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_parsed_or_zero() {
        assert_eq!(duration_seconds("4:58"), 298);
        assert_eq!(duration_seconds("1:02:03"), 3723);
        assert_eq!(duration_seconds("abc"), 0);
        assert_eq!(duration_seconds(""), 0);
        assert_eq!(duration_seconds("1:2"), 0);
    }

    #[test]
    fn initial_data_is_braced_not_regexed() {
        let html = "<script>var ytInitialData = {\"a\":{\"b\":\"}\"} , \"c\": [1,2]};</script>";
        let parsed = parse_initial_data(html).expect("parsed");
        assert_eq!(parsed["a"]["b"], "}");
        assert_eq!(parsed["c"][1], 2);
        assert!(parse_initial_data("<html>nothing</html>").is_none());
    }

    #[test]
    fn videos_are_collected_and_deduplicated() {
        let root = json!({
            "contents": {
                "videoRenderer": { "videoId": "dQw4w9WgXcQ", "title": { "simpleText": "Song" }, "lengthText": { "simpleText": "3:33" } },
                "adSlotRenderer": { "videoRenderer": { "videoId": "aaaaaaaaaaa", "title": { "simpleText": "Ad" } } },
                "shelf": { "videoRenderer": { "videoId": "dQw4w9WgXcQ", "title": { "simpleText": "Same" } } }
            },
            "second": { "videoRenderer": { "videoId": "bbbbbbbbbbb", "title": { "runs": [{ "text": "Other" }] } } }
        });
        let items = collect_videos(&root, 30);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["id"], "dQw4w9WgXcQ");
        assert_eq!(items[1]["title"], "Other");
    }

    #[test]
    fn ranking_demotes_covers_and_live_when_not_asked() {
        let items = vec![
            json!({ "id": "a", "title": "Kesariya (cover)", "channel": "x", "durationSec": 200 }),
            json!({ "id": "b", "title": "Kesariya", "channel": "Sony Music India", "durationSec": 268, "artist": true }),
            json!({ "id": "c", "title": "Kesariya live", "channel": "x", "durationSec": 268, "live": true }),
        ];
        let ranked = rank_for_play("kesariya", &items);
        assert_eq!(ranked[0]["id"], "b");
        assert_eq!(ranked[2]["id"], "c");
    }

    #[test]
    fn related_groups_matching_then_rest_then_versions() {
        let seed = json!({ "id": "s", "title": "Kesariya - Brahmastra", "channel": "Sony Music India", "durationSec": 268 });
        let pool = vec![
            json!({ "id": "v1", "title": "Kesariya slowed", "channel": "someone", "durationSec": 200 }),
            json!({ "id": "m1", "title": "Brahmastra theme", "channel": "Sony Music India", "durationSec": 268 }),
            json!({ "id": "x1", "title": "Different", "channel": "other", "durationSec": 200 }),
            json!({ "id": "live", "title": "Kesariya live", "channel": "Sony Music India", "durationSec": 200, "live": true }),
            json!({ "id": "long", "title": "Kesariya", "channel": "Sony Music India", "durationSec": 5000 }),
        ];
        let ordered = order_related(&seed, &pool, &HashSet::new());
        let ids: Vec<&str> = ordered.iter().map(|item| item["id"].as_str().unwrap_or("")).collect();
        assert_eq!(ids, vec!["m1", "x1", "v1"]);
    }

    #[test]
    fn latest_puts_one_live_stream_third() {
        let items = vec![
            json!({ "id": "1" }), json!({ "id": "2" }), json!({ "id": "live1", "live": true }),
            json!({ "id": "3" }), json!({ "id": "live2", "live": true }),
        ];
        let ordered = order_latest(&items);
        let ids: Vec<&str> = ordered.iter().map(|item| item["id"].as_str().unwrap_or("")).collect();
        assert_eq!(ids, vec!["1", "2", "live1", "3", "live2"]);
    }

    #[test]
    fn links_are_parsed_per_platform() {
        let youtube = parse_link("https://youtu.be/dQw4w9WgXcQ").unwrap();
        assert_eq!(youtube["platform"], "youtube");
        assert_eq!(youtube["pageUrl"], "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        let shorts = parse_link("https://www.youtube.com/shorts/dQw4w9WgXcQ").unwrap();
        assert_eq!(shorts["id"], "dQw4w9WgXcQ");
        assert!(parse_link("https://example.com/watch?v=dQw4w9WgXcQ").is_none());

        let tiktok = parse_link("https://www.tiktok.com/@user/video/1234567890").unwrap();
        assert_eq!(tiktok["id"], "1234567890");
        assert!(tiktok["embedUrl"].as_str().unwrap_or("").starts_with("https://www.tiktok.com/player/v1/"));

        let instagram = parse_link("https://instagram.com/reels/ABC_123-xyz/?x=1").unwrap();
        assert_eq!(instagram["id"], "ABC_123-xyz");
        assert_eq!(instagram["embedUrl"], "https://www.instagram.com/reel/ABC_123-xyz/embed/");

        let vimeo = parse_link("https://vimeo.com/123456789").unwrap();
        assert_eq!(vimeo["embedUrl"], "https://player.vimeo.com/video/123456789?autoplay=1");

        let dailymotion = parse_link("https://dai.ly/x7tgad0").unwrap();
        assert_eq!(dailymotion["id"], "x7tgad0");

        let facebook = parse_link("https://www.facebook.com/watch/?v=12345").unwrap();
        assert!(facebook["pageUrl"].as_str().unwrap_or("").ends_with("?v=12345"));
    }

    #[test]
    fn external_links_are_https_platforms_only() {
        assert!(is_allowed_external("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        assert!(!is_allowed_external("http://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        assert!(!is_allowed_external("https://example.com/"));
        assert!(!is_allowed_external("not a url"));
    }

    #[test]
    fn html_entities_are_decoded() {
        assert_eq!(decode_html("a &amp; b &#39;c&#x27; &lt;d&gt;"), "a & b 'c' <d>");
        assert_eq!(decode_html("no entities"), "no entities");
        assert_eq!(decode_html("&unknown;"), "&unknown;");
    }

    #[test]
    fn social_titles_lose_the_platform_wrapping() {
        assert_eq!(social_title("Arham on TikTok: my caption | TikTok"), "my caption");
        assert_eq!(social_title("“quoted”"), "quoted");
    }

    #[test]
    fn normalization_keeps_letters_of_every_script() {
        assert_eq!(normalize("Kesariya (Official)"), "kesariya official");
        assert_eq!(normalize("  Música  "), "musica");
        assert_eq!(normalize("اردو گانا"), "اردو گانا");
    }

    #[test]
    fn unsupported_finder_work_says_so() {
        let finder = create_media_finder();
        assert_eq!(finder.find(&json!({ "url": "https://example.com/x" })).unwrap_err().code, "UNSUPPORTED_LINK");
        assert_eq!(finder.find(&json!({})).unwrap_err().code, "EMPTY_QUERY");
        assert_eq!(finder.find(&json!({ "query": "kesariya" })).unwrap_err().code, "UNAVAILABLE");
        assert!(finder.related("dQw4w9WgXcQ", &json!({})).is_empty());
    }
}
