// Port of FONIX-GEN1/Fonix/services/visual-page-capture.js.
//
// Full-page PNG of the Visual Hub page. The pure parts are ported: freezing
// `vh` units against the hub's viewport height, attribute escaping and the
// sandboxed shell document. captureVisualPage itself needs Electron's
// offscreen BrowserWindow and the DevTools protocol, so it reports
// capture_unavailable instead of returning a fake image.

#![allow(dead_code)]

use serde_json::Value;

/// Chromium ki tasveer ki hadd ~16,384 px hai.
const MAX_DIMENSION: usize = 16_000;
/// 2x par itne pixels tak; is se bari tasveer 1x par banti hai.
const MAX_PIXELS: usize = 48_000_000;
const SETTLE_MS: u64 = 1300;
const RESIZE_SETTLE_MS: u64 = 450;
const GROW_SETTLE_MS: u64 = 500;
const TIMEOUT_MS: u64 = 25_000;
/// data: URL ki hadd ~2 MB hai; base64 se pehle is se bara document rad.
const MAX_DOCUMENT_CHARS: usize = 1_200_000;

fn clamp(value: f64, lo: f64, hi: f64) -> f64 {
    value.max(lo).min(hi)
}

fn find_ci(haystack: &str, needle: &str) -> Option<usize> {
    // ASCII-only lowering keeps byte offsets identical.
    haystack.to_ascii_lowercase().find(&needle.to_ascii_lowercase())
}

/// `vh` ko px mein jama dena: page jitna lamba karne par hero poora page na phail jaye.
pub fn freeze_viewport_units(html: &str, view_height: f64) -> String {
    let with_blocks = replace_style_blocks(html, view_height);
    replace_style_attributes(&with_blocks, view_height)
}

fn fix_vh(css: &str, view_height: f64) -> String {
    let chars: Vec<char> = css.chars().collect();
    let mut out = String::with_capacity(css.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_digit() || c == '.' {
            let start = i;
            let mut j = i;
            while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == '.') {
                j += 1;
            }
            let number_text: String = chars[start..j].iter().collect();
            let mut k = j;
            if k < chars.len() && matches!(chars[k], 'd' | 's' | 'l') {
                k += 1;
            }
            let is_vh = k + 1 < chars.len()
                && chars[k] == 'v'
                && chars[k + 1] == 'h'
                && !(k + 2 < chars.len()
                    && (chars[k + 2].is_ascii_alphanumeric() || chars[k + 2] == '_'));
            if let Ok(number) = number_text.parse::<f64>() {
                if is_vh {
                    out.push_str(&format!("{:.2}px", number * view_height / 100.0));
                    i = k + 2;
                    continue;
                }
            }
            out.extend(chars[start..j].iter());
            i = j;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn replace_style_blocks(html: &str, view_height: f64) -> String {
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0;
    loop {
        let Some(open_rel) = find_ci(&html[cursor..], "<style") else {
            out.push_str(&html[cursor..]);
            break;
        };
        let open = cursor + open_rel;
        let after = open + "<style".len();
        let boundary = html[after..]
            .chars()
            .next()
            .map(|c| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(true);
        if !boundary {
            out.push_str(&html[cursor..after]);
            cursor = after;
            continue;
        }
        let Some(tag_rel) = html[after..].find('>') else {
            out.push_str(&html[cursor..]);
            break;
        };
        let tag_end = after + tag_rel + 1;
        let Some(close_rel) = find_ci(&html[tag_end..], "</style") else {
            out.push_str(&html[cursor..]);
            break;
        };
        let close = tag_end + close_rel;
        let Some(close_tag_rel) = html[close..].find('>') else {
            out.push_str(&html[cursor..]);
            break;
        };
        let close_end = close + close_tag_rel + 1;
        out.push_str(&html[cursor..tag_end]);
        out.push_str(&fix_vh(&html[tag_end..close], view_height));
        out.push_str(&html[close..close_end]);
        cursor = close_end;
    }
    out
}

fn skip_ws(text: &str, i: &mut usize) {
    while *i < text.len() {
        let c = text[*i..].chars().next().unwrap();
        if c.is_whitespace() {
            *i += c.len_utf8();
        } else {
            break;
        }
    }
}

fn replace_style_attributes(html: &str, view_height: f64) -> String {
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0;
    loop {
        let Some(rel) = find_ci(&html[cursor..], "style") else {
            out.push_str(&html[cursor..]);
            break;
        };
        let at = cursor + rel;
        let prev_ok = html[..at]
            .chars()
            .next_back()
            .map(|c| c.is_whitespace())
            .unwrap_or(false);
        if !prev_ok {
            out.push_str(&html[cursor..at + 5]);
            cursor = at + 5;
            continue;
        }
        let mut i = at + 5;
        skip_ws(html, &mut i);
        if !html[i..].starts_with('=') {
            out.push_str(&html[cursor..at + 5]);
            cursor = at + 5;
            continue;
        }
        i += 1;
        skip_ws(html, &mut i);
        let Some(quote) = html[i..].chars().next().filter(|c| *c == '"' || *c == '\'') else {
            out.push_str(&html[cursor..at + 5]);
            cursor = at + 5;
            continue;
        };
        i += 1;
        let Some(end_rel) = html[i..].find(quote) else {
            out.push_str(&html[cursor..]);
            break;
        };
        let end = i + end_rel;
        out.push_str(&html[cursor..i]);
        out.push_str(&fix_vh(&html[i..end], view_height));
        out.push(quote);
        cursor = end + 1;
    }
    out
}

pub fn escape_attribute(text: &str) -> String {
    text.replace('&', "&amp;").replace('"', "&quot;")
}

pub fn shell_document(page_document: &str, view_height: f64) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><style>html,body{{margin:0;background:#000}}iframe{{display:block;width:100%;border:0}}</style></head><body><iframe sandbox=\"allow-scripts\" style=\"height:{view_height}px\" srcdoc=\"{}\"></iframe></body></html>",
        escape_attribute(page_document)
    )
}

/// `html` = page ka poora document, `width` / `height` = hub mein page ka size.
/// Wapsi: `{ png, width, height, scale }` — magar capture Chromium chahta hai.
pub fn capture_visual_page(input: &Value) -> Result<Value, String> {
    let html = input.get("html").and_then(Value::as_str).unwrap_or("");
    if html.trim().is_empty() {
        return Err("empty_page".to_string());
    }
    // The offscreen BrowserWindow, DevTools protocol and PNG encoding are
    // Electron-only; there is no screenshot surface in this runtime.
    // shortcut: reuse a webview screenshot API when the host provides one.
    Err("capture_unavailable".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_units_are_frozen() {
        let html = "<style>.a{height:100vh}</style><div style=\"width: 50vh\">";
        let fixed = freeze_viewport_units(html, 800.0);
        assert!(fixed.contains("height:800.00px"));
        assert!(fixed.contains("width: 400.00px"));
    }

    #[test]
    fn shell_escapes_the_document() {
        let shell = shell_document("<p style=\"x\">a & b</p>", 600.0);
        assert!(shell.contains("height:600px"));
        assert!(shell.contains("&quot;x&quot;"));
        assert!(shell.contains("a &amp; b"));
    }
}
