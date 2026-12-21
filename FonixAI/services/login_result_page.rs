// Port of FONIX-GEN1/Fonix/services/login-result-page.js.
//
// The page the browser shows after Google sign-in (localhost callback): a
// small onboarding-styled card with a "Back to Fonix app" button. Fonts and
// logo are inlined as data: URLs so the page needs nothing from the network.
// Not ported: nothing; asset roots are passed in instead of using __dirname.

use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LoginKind {
    Ok,
    Fail,
    #[default]
    Done,
}

impl LoginKind {
    pub fn parse(value: &str) -> Self {
        match value {
            "ok" => LoginKind::Ok,
            "fail" => LoginKind::Fail,
            _ => LoginKind::Done,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LoginResultOptions {
    pub kind: LoginKind,
    pub message: String,
    pub email: String,
    pub nonce: String,
}

pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        out.push(ALPHABET[b0 >> 2] as char);
        out.push(ALPHABET[((b0 & 3) << 4) | (b1 >> 4)] as char);
        out.push(if chunk.len() > 1 { ALPHABET[((b1 & 15) << 2) | (b2 >> 6)] as char } else { '=' });
        out.push(if chunk.len() > 2 { ALPHABET[b2 & 63] as char } else { '=' });
    }
    out
}

fn read_base64(asset_roots: &[PathBuf], rel: &str) -> String {
    for root in asset_roots {
        if let Ok(bytes) = fs::read(root.join(rel)) {
            return base64_encode(&bytes);
        }
    }
    String::new()
}

/// Single-pass token substitution: inserted values are never re-scanned.
fn fill(template: &str, values: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("@@") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("@@") else { break };
        let name = &after[..end];
        out.push_str(&rest[..start]);
        match values.iter().find(|(key, _)| *key == name) {
            Some((_, value)) => out.push_str(value),
            None => out.push_str(&rest[start..start + 2 + end + 2]),
        }
        rest = &rest[start + 2 + end + 2..];
    }
    out.push_str(rest);
    out
}

fn encode_uri_component(text: &str) -> String {
    let mut out = String::new();
    for &byte in text.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\''
            | b'(' | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

struct PageCopy {
    title: &'static str,
    heading: &'static str,
    note: &'static str,
}

fn copy_for(kind: LoginKind) -> PageCopy {
    match kind {
        LoginKind::Ok => PageCopy {
            title: "Signed in · Fonix",
            heading: "You're signed in",
            note: "You can close this tab after that.",
        },
        LoginKind::Fail => PageCopy {
            title: "Sign-in failed · Fonix",
            heading: "Sign-in didn't work",
            note: "You can close this tab after that.",
        },
        LoginKind::Done => PageCopy {
            title: "Fonix",
            heading: "This page is finished",
            note: "You can close this tab.",
        },
    }
}

const BADGE_OK: &str = r#"<svg viewBox="0 0 16 16"><path d="M4 8.4l2.6 2.6L12 5.6" /></svg>"#;
const BADGE_FAIL: &str = r#"<svg viewBox="0 0 16 16"><path d="M8 4.5v4.5M8 11.6v.1" /></svg>"#;
const ARROW: &str = r#"<svg viewBox="0 0 20 20" aria-hidden="true"><path d="M4 10h11M11 5.5l4.5 4.5-4.5 4.5" /></svg>"#;

/// The full HTML page. `asset_roots` replaces the JS `public/` + `dist/`
/// lookup: fonts are read from `onboarding/fonts/`, the logo from
/// `logo_withoutbackground.png`.
pub fn login_result_page(opts: &LoginResultOptions, asset_roots: &[PathBuf]) -> String {
    let copy = copy_for(opts.kind);
    let bad = opts.kind == LoginKind::Fail;

    // shortcut: no module-level asset cache; the page is rendered once per login.
    let face = |family: &str, weight: u32, file: &str| -> String {
        let data = read_base64(asset_roots, &format!("onboarding/fonts/{file}"));
        if data.is_empty() {
            String::new()
        } else {
            format!(
                "@font-face{{font-family:\"{family}\";font-weight:{weight};font-display:swap;src:url(data:font/woff2;base64,{data}) format(\"woff2\");}}"
            )
        }
    };
    let fonts = [
        face("OB Condensed", 500, "barlow-condensed-latin-500-normal.woff2"),
        face("OB Condensed", 600, "barlow-condensed-latin-600-normal.woff2"),
        face("OB Sans", 400, "barlow-latin-400-normal.woff2"),
        face("OB Sans", 500, "barlow-latin-500-normal.woff2"),
    ]
    .join("\n");

    let logo_data = read_base64(asset_roots, "logo_withoutbackground.png");
    let logo = if logo_data.is_empty() { String::new() } else { format!("data:image/png;base64,{logo_data}") };
    let favicon = if logo.is_empty() {
        String::new()
    } else {
        format!("<link rel=\"icon\" type=\"image/png\" href=\"{logo}\" />")
    };
    let logo_img = if logo.is_empty() {
        String::new()
    } else {
        format!("<img class=\"logo\" src=\"{logo}\" alt=\"Fonix\" />")
    };

    let sub = match opts.kind {
        LoginKind::Ok => {
            if opts.email.is_empty() {
                format!("<i class=\"badge\">{BADGE_OK}</i><span>Your account is connected.</span>")
            } else {
                format!("<i class=\"badge\">{BADGE_OK}</i><span>{}</span>", escape_html(&opts.email))
            }
        }
        LoginKind::Fail => {
            let message = if opts.message.is_empty() { "Something went wrong." } else { opts.message.as_str() };
            format!("<i class=\"badge\">{BADGE_FAIL}</i><span>{}</span>", escape_html(message))
        }
        LoginKind::Done => "<span>Go back to the Fonix app to continue.</span>".to_string(),
    };

    let action = if opts.nonce.is_empty() {
        format!("<p class=\"note\" id=\"note\">Go back to the Fonix app. {}</p>", copy.note)
    } else {
        format!(
            "<button type=\"button\" id=\"back\" class=\"btn\"><span>Back to Fonix app</span>{ARROW}</button>\n    <p class=\"note\" id=\"note\">{}</p>",
            copy.note
        )
    };

    let script = if opts.nonce.is_empty() {
        String::new()
    } else {
        SCRIPT.replace("@@NONCE@@", &json_string(&encode_uri_component(&opts.nonce)))
    };

    let tone = if bad { "255 107 116" } else { "69 240 168" };
    fill(
        TEMPLATE,
        &[
            ("TITLE", copy.title.to_string()),
            ("FAVICON", favicon),
            ("FONTS", fonts),
            ("TONE", tone.to_string()),
            ("LOGO_IMG", logo_img),
            ("HEADING", copy.heading.to_string()),
            ("SUB", sub),
            ("ACTION", action),
            ("SCRIPT", script),
        ],
    )
}

const SCRIPT: &str = r##"<script>
(() => {
  const btn = document.getElementById('back');
  const note = document.getElementById('note');
  btn.addEventListener('click', async () => {
    btn.disabled = true;
    try {
      const res = await fetch('/return?n=' + @@NONCE@@, { method: 'POST' });
      if (!res.ok) throw new Error('not ok');
      note.textContent = 'Fonix is open. You can close this tab now.';
      note.classList.add('is-done');
    } catch (e) {
      note.textContent = 'Please open the Fonix app from your taskbar or Dock.';
    } finally {
      setTimeout(() => { btn.disabled = false; }, 1500);
    }
  });
})();
</script>"##;

const TEMPLATE: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>@@TITLE@@</title>
@@FAVICON@@
<style>
@@FONTS@@
:root {
  --a: 95 225 255;
  --tone: @@TONE@@;
  --ink: 242 250 253;
  --text: 182 202 213;
  --dim: 124 148 162;
  --display: "OB Condensed", "Barlow Condensed", "Arial Narrow", "Segoe UI", sans-serif;
  --sans: "OB Sans", "Barlow", "Segoe UI", system-ui, sans-serif;
}
* { box-sizing: border-box; }
html, body { height: 100%; margin: 0; }
body {
  min-height: 100vh;
  display: grid;
  place-items: center;
  padding: 32px 24px;
  background: radial-gradient(circle at 50% 58%, rgb(var(--a) / 0.07), transparent 40%), #02060a;
  color: rgb(var(--text));
  font-family: var(--sans);
  -webkit-font-smoothing: antialiased;
}
main {
  display: flex;
  flex-direction: column;
  align-items: center;
  max-width: 460px;
  text-align: center;
  animation: settle 500ms cubic-bezier(0.16, 1, 0.3, 1) both;
}
.logo { width: 34px; height: 34px; object-fit: contain; opacity: 0.9; margin-bottom: 26px; }
h1 {
  margin: 0;
  font: 500 clamp(34px, 5vw, 46px)/1.1 var(--display);
  letter-spacing: 0.01em;
  color: rgb(var(--ink));
}
.sub {
  display: inline-flex;
  align-items: flex-start;
  gap: 9px;
  margin: 14px 0 0;
  font-size: 16px;
  line-height: 1.5;
  color: rgb(var(--text) / 0.9);
  text-align: left;
  overflow-wrap: anywhere;
}
.badge {
  flex: none;
  display: grid;
  place-items: center;
  width: 20px;
  height: 20px;
  margin-top: 2px;
  border-radius: 50%;
  background: rgb(var(--tone) / 0.16);
}
.badge svg {
  width: 13px;
  height: 13px;
  fill: none;
  stroke: rgb(var(--tone));
  stroke-width: 2.2;
  stroke-linecap: round;
  stroke-linejoin: round;
}
/* Safhe ka ek hi kaam: bhara hua, chamakta, sab se pehle nazar aane wala. */
.btn {
  display: inline-flex;
  align-items: center;
  gap: 12px;
  margin-top: 40px;
  padding: 19px 34px 18px 38px;
  border: 0;
  background: rgb(var(--a));
  color: #02060a;
  font: 600 18px/1 var(--display);
  letter-spacing: 0.14em;
  text-transform: uppercase;
  cursor: pointer;
  box-shadow: 0 0 0 1px rgb(var(--a)), 0 12px 44px rgb(var(--a) / 0.34);
  transition: background 150ms, box-shadow 150ms, transform 150ms;
}
.btn svg {
  width: 20px;
  height: 20px;
  fill: none;
  stroke: currentColor;
  stroke-width: 2;
  stroke-linecap: round;
  stroke-linejoin: round;
  transition: transform 150ms;
}
.btn:hover:not(:disabled) {
  background: rgb(160 238 255);
  box-shadow: 0 0 0 1px rgb(160 238 255), 0 14px 54px rgb(var(--a) / 0.5);
  transform: translateY(-1px);
}
.btn:hover:not(:disabled) svg { transform: translateX(3px); }
.btn:active:not(:disabled) { transform: translateY(0); }
.btn:focus-visible { outline: 2px solid rgb(var(--ink)); outline-offset: 4px; }
.btn:disabled { opacity: 0.6; cursor: default; }
.note { margin: 16px 0 0; font-size: 13px; line-height: 1.5; color: rgb(var(--dim)); }
.note.is-done { color: rgb(69 240 168 / 0.9); }
@keyframes settle { from { opacity: 0; transform: translateY(8px); } to { opacity: 1; transform: none; } }
@media (prefers-reduced-motion: reduce) {
  *, *::before, *::after { animation-duration: 1ms !important; transition-duration: 1ms !important; }
}
</style>
</head>
<body>
  <main>
    @@LOGO_IMG@@
    <h1>@@HEADING@@</h1>
    <p class="sub">@@SUB@@</p>
    @@ACTION@@
  </main>
@@SCRIPT@@
</body>
</html>"##;
