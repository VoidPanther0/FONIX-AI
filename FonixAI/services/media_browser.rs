// Port of FONIX-GEN1/Fonix/services/media-browser.js.
// Opens a found video in the user's own browser and controls Windows media
// playback (GlobalSystemMediaTransportControls). The SMTC PowerShell helper is
// not spawned here, so media control reports unavailable; the pure parts -
// action checks, script building, reply wording - are ported.

use serde_json::{json, Value};

pub const CONTROL_TIMEOUT_MS: u64 = 9000;
const ACTIONS: [&str; 5] = ["pause", "resume", "next", "previous", "quiet"];

const SMTC_SCRIPT: &str = r##"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false
$Action = '__ACTION__'
$Hint = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('__HINT__'))
function Emit($o) { [Console]::Out.WriteLine(($o | ConvertTo-Json -Compress)) }
function Norm([string]$t) { if (-not $t) { return '' }; return ($t.ToLowerInvariant() -replace '[^\p{L}\p{N}]', '') }
try {
  Add-Type -AssemblyName System.Runtime.WindowsRuntime
  $asTask = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -match '^IAsyncOperation.1$'
  } | Select-Object -First 1
  function Await($op, [Type]$type) {
    $t = $asTask.MakeGenericMethod($type).Invoke($null, @($op))
    if (-not $t.Wait(4000)) { throw 'media API timeout' }
    return $t.Result
  }
  $M = [Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager, Windows.Media.Control, ContentType = WindowsRuntime]
  $P = [Windows.Media.Control.GlobalSystemMediaTransportControlsSessionMediaProperties, Windows.Media.Control, ContentType = WindowsRuntime]
  $mgr = Await ($M::RequestAsync()) $M
  $cur = $mgr.GetCurrentSession()
  $curApp = if ($cur) { $cur.SourceAppUserModelId } else { '' }
  $hint = Norm $Hint
  function TitleOf($s) { try { return [string](Await ($s.TryGetMediaPropertiesAsync()) $P).Title } catch { return '' } }
  $all = @()
  foreach ($s in $mgr.GetSessions()) {
    $title = TitleOf $s
    $n = Norm $title
    $all += [pscustomobject]@{
      s = $s; app = $s.SourceAppUserModelId; title = $title
      status = [string]$s.GetPlaybackInfo().PlaybackStatus
      current = ($s.SourceAppUserModelId -eq $curApp)
      hinted = ($hint.Length -ge 4 -and $n.Length -ge 4 -and ($n.Contains($hint) -or $hint.Contains($n)))
    }
  }
  function Pick($rows) { foreach ($r in $rows) { if ($r) { return $r } }; return $null }
  $playing = @($all | Where-Object { $_.status -eq 'Playing' })
  $paused = @($all | Where-Object { $_.status -eq 'Paused' })
  if ($Action -eq 'quiet') {
    $n = 0
    foreach ($r in $playing) { if (Await ($r.s.TryPauseAsync()) ([bool])) { $n++ } }
    Emit @{ ok = $true; action = $Action; paused = $n }
    exit 0
  }
  if (-not $all.Count) { Emit @{ ok = $false; action = $Action; reason = 'none' }; exit 0 }
  $target = $null
  if ($Action -eq 'pause') {
    $target = Pick @(($playing | Where-Object hinted | Select-Object -First 1), ($playing | Where-Object current | Select-Object -First 1), ($playing | Select-Object -First 1))
    if (-not $target) { Emit @{ ok = $true; action = $Action; already = 'paused' }; exit 0 }
    $done = Await ($target.s.TryPauseAsync()) ([bool])
  } elseif ($Action -eq 'resume') {
    if ($playing.Count) { $r = $playing[0]; Emit @{ ok = $true; action = $Action; already = 'playing'; title = $r.title; app = $r.app }; exit 0 }
    $target = Pick @(($paused | Where-Object hinted | Select-Object -First 1), ($paused | Where-Object current | Select-Object -First 1), ($paused | Select-Object -First 1))
    if (-not $target) { Emit @{ ok = $false; action = $Action; reason = 'none' }; exit 0 }
    $done = Await ($target.s.TryPlayAsync()) ([bool])
  } else {
    $target = Pick @(($all | Where-Object hinted | Select-Object -First 1), ($playing | Select-Object -First 1), ($all | Where-Object current | Select-Object -First 1), $all[0])
    $before = $target.title
    if ($Action -eq 'next') { $done = Await ($target.s.TrySkipNextAsync()) ([bool]) } else { $done = Await ($target.s.TrySkipPreviousAsync()) ([bool]) }
    for ($i = 0; $i -lt 12 -and $done; $i++) {
      Start-Sleep -Milliseconds 250
      $now = TitleOf $target.s
      if ($now -and $now -ne $before) { $target.title = $now; break }
    }
  }
  Emit @{ ok = [bool]$done; action = $Action; title = $target.title; app = $target.app }
} catch {
  Emit @{ ok = $false; action = $Action; reason = 'error'; error = [string]$_.Exception.Message }
}
"##;

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { ALPHABET[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { ALPHABET[n as usize & 63] as char } else { '=' });
    }
    out
}

/// The SMTC script with the action and the base64 hint filled in.
pub fn build_smtc_script(action: &str, hint: &str) -> Result<String, String> {
    if !ACTIONS.contains(&action) {
        return Err(format!("Unknown media action \"{action}\""));
    }
    let hint: String = hint.chars().take(200).collect();
    let hint64 = base64_encode(hint.as_bytes());
    // Replace only the first occurrence, like String#replace with a string.
    let script = SMTC_SCRIPT.replacen("__ACTION__", action, 1);
    Ok(script.replacen("__HINT__", &hint64, 1))
}

/// Runs Windows media control. Never throws in the JS: it answers with a
/// reason. Spawning PowerShell is not ported, so Windows reports unavailable.
pub fn run_media_control(action: &str, hint: &str) -> Value {
    if !cfg!(windows) {
        return json!({ "ok": false, "action": action, "reason": "unsupported" });
    }
    if let Err(error) = build_smtc_script(action, hint) {
        return json!({ "ok": false, "action": action, "reason": "error", "error": error });
    }
    // shortcut: the SMTC PowerShell helper is not spawned, upgrade when a
    // shell-runner backend lands.
    json!({ "ok": false, "action": action, "reason": "unavailable" })
}

fn normalize_action(value: Option<&Value>) -> String {
    let text = match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    text.to_lowercase()
}

fn number(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => {
            let text = s.trim();
            if text.is_empty() { 0.0 } else { text.parse::<f64>().unwrap_or(f64::NAN) }
        }
        Some(Value::Bool(true)) => 1.0,
        Some(Value::Bool(false)) | Some(Value::Null) => 0.0,
        // Number(undefined) is NaN, and the JS message shows it.
        None => f64::NAN,
        _ => f64::NAN,
    }
}

/// The media browser: keeps the last search so "the second one" and media
/// control's hint still work. Opening a browser is not ported.
pub struct MediaBrowser {
    last: Option<Value>,
    locked: bool,
}

impl Default for MediaBrowser {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaBrowser {
    pub fn new() -> Self {
        Self { last: None, locked: false }
    }

    /// Face Lock: while locked nothing listens.
    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
    }

    pub fn play(&mut self, _args: &Value) -> Value {
        if self.locked {
            return json!({ "ok": false, "code": "LOCKED", "error": "Fonix is locked right now." });
        }
        // shortcut: searching YouTube and opening the browser are not ported,
        // upgrade with an HTTP client and a browser-open backend.
        json!({ "ok": false, "code": "UNAVAILABLE", "error": "Playing media is not available in this build." })
    }

    pub fn control(&mut self, args: &Value) -> Value {
        let mut action = normalize_action(args.get("action"));
        if action == "close" || action == "stop" {
            action = "pause".to_string();
        }
        if action == "pick" {
            if self.locked {
                return json!({ "ok": false, "code": "LOCKED", "error": "Fonix is locked right now." });
            }
            let n = number(args.get("number")).floor();
            let item = self
                .last
                .as_ref()
                .and_then(|last| last.get("items"))
                .and_then(Value::as_array)
                .and_then(|items| {
                    if n >= 1.0 { items.get(n as usize - 1) } else { None }
                })
                .cloned();
            let Some(_item) = item else {
                let error = if self.last.is_some() {
                    format!("There is no number {n} in the last list.")
                } else {
                    "Nothing was searched yet.".to_string()
                };
                return json!({ "ok": false, "code": "NO_LIST", "error": error });
            };
            return json!({ "ok": false, "code": "UNAVAILABLE", "error": "Opening the browser is not available in this build." });
        }
        if !["pause", "resume", "next", "previous"].contains(&action.as_str()) {
            return json!({ "ok": false, "code": "BAD_ACTION", "error": format!("Unknown action \"{action}\".") });
        }
        let hint = self
            .last
            .as_ref()
            .and_then(|last| last.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let reply = run_media_control(&action, &hint);
        if reply["ok"] != Value::Bool(true) {
            return match reply["reason"].as_str().unwrap_or("") {
                "none" => json!({ "ok": false, "code": "NOTHING_PLAYING", "error": "Nothing is playing in the browser right now." }),
                "unsupported" => json!({ "ok": false, "code": "UNSUPPORTED", "error": "Media control works on Windows only." }),
                "unavailable" => json!({ "ok": false, "code": "UNAVAILABLE", "error": "Media control is not available in this build." }),
                _ => json!({ "ok": false, "code": "CONTROL_FAILED", "error": "The browser did not take the command. They can use the play/pause button there." }),
            };
        }
        let reply_title = reply["title"].as_str().map(str::to_string);
        if let (Some(title), true) = (&reply_title, action == "next" || action == "previous") {
            let mut next = self.last.clone().unwrap_or_else(|| json!({ "items": [] }));
            next["title"] = json!(title);
            self.last = Some(next);
        }
        let result = match reply["already"].as_str() {
            Some("paused") => "It was already paused.",
            Some("playing") => "It is already playing.",
            _ => match action.as_str() {
                "pause" => "Paused.",
                "resume" => "Playing again.",
                "next" => "Skipped to the next video.",
                _ => "Went back.",
            },
        };
        let mut out = json!({ "ok": true, "result": result });
        if let Some(title) = reply_title {
            if action != "pause" {
                let clipped: String = title.chars().take(200).collect();
                out["playing"] = json!({ "title": clipped });
            }
        }
        out
    }

    /// The old `play-youtube-video` route - an id -> browser.
    pub fn play_video_id(&mut self, video_id: &str) -> Value {
        self.play(&json!({ "url": format!("https://www.youtube.com/watch?v={video_id}") }))
    }
}

pub fn create_media_browser() -> MediaBrowser {
    MediaBrowser::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smtc_script_is_filled_in() {
        let script = build_smtc_script("pause", "Kesariya").expect("script");
        assert!(script.contains("$Action = 'pause'"));
        assert!(!script.contains("__ACTION__"));
        assert!(!script.contains("__HINT__"));
        assert!(script.contains(&base64_encode("Kesariya".as_bytes())));
    }

    #[test]
    fn unknown_actions_are_rejected() {
        assert!(build_smtc_script("dance", "").is_err());
        let reply = run_media_control("dance", "");
        if cfg!(windows) {
            assert_eq!(reply["reason"], "error");
        } else {
            assert_eq!(reply["reason"], "unsupported");
        }
    }

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn control_normalizes_and_rejects_actions() {
        let mut browser = create_media_browser();
        let bad = browser.control(&json!({ "action": "dance" }));
        assert_eq!(bad["code"], "BAD_ACTION");
        let pick = browser.control(&json!({ "action": "pick", "number": 2 }));
        assert_eq!(pick["code"], "NO_LIST");
        assert_eq!(pick["error"], "Nothing was searched yet.");
        let pause = browser.control(&json!({ "action": "close" }));
        if cfg!(windows) {
            assert_eq!(pause["code"], "UNAVAILABLE");
        } else {
            assert_eq!(pause["code"], "UNSUPPORTED");
        }
    }

    #[test]
    fn play_is_unavailable_or_locked() {
        let mut browser = create_media_browser();
        assert_eq!(browser.play(&json!({ "query": "kesariya" }))["code"], "UNAVAILABLE");
        browser.set_locked(true);
        assert_eq!(browser.play(&json!({ "query": "kesariya" }))["code"], "LOCKED");
        assert_eq!(browser.play_video_id("dQw4w9WgXcQ")["code"], "LOCKED");
    }
}
