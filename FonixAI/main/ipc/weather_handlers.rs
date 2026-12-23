// Port of FONIX-GEN1/Fonix/main/ipc/weather-handlers.js, wired to the real
// MET Norway service (services/weather.rs). HTTP goes through curl.exe like
// the other host fetchers, so no new dependency is needed.

use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use crate::services::weather::{FetchError, FetchResponse, Weather};

static WEATHER: OnceLock<Mutex<Weather>> = OnceLock::new();

fn curl_fetch(url: &str, headers: &[(&str, &str)]) -> Result<FetchResponse, FetchError> {
    let mut cmd = std::process::Command::new("curl.exe");
    cmd.args([
        "-sS",
        "-L",
        "--max-time",
        "15",
        "-w",
        "\n__STATUS__%{http_code}",
    ]);
    for (key, value) in headers {
        cmd.arg("-H").arg(format!("{key}: {value}"));
    }
    cmd.arg(url);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().map_err(|e| FetchError::Network(e.to_string()))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let Some((body, status)) = text.rsplit_once("\n__STATUS__") else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(FetchError::Network(if err.is_empty() { "curl failed".into() } else { err }));
    };
    let status: u16 = status.trim().parse().unwrap_or(0);
    if status == 0 {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(FetchError::Network(if err.is_empty() { "network".into() } else { err }));
    }
    Ok(FetchResponse::new(status, body))
}

fn weather() -> &'static Mutex<Weather> {
    WEATHER.get_or_init(|| Mutex::new(Weather::new(Box::new(curl_fetch))))
}

pub fn handle(channel: &str, args: &[Value]) -> Option<Value> {
    if channel != "weather:get" {
        return None;
    }
    let arg = args.first().cloned().unwrap_or(Value::Null);
    let (lat, lon) = if arg.is_object() {
        (
            arg.get("lat").cloned().unwrap_or(Value::Null),
            arg.get("lon").cloned().unwrap_or(Value::Null),
        )
    } else {
        (
            args.first().cloned().unwrap_or(Value::Null),
            args.get(1).cloned().unwrap_or(Value::Null),
        )
    };
    let mut service = weather().lock().unwrap_or_else(|e| e.into_inner());
    Some(service.get(&lat, &lon))
}

pub fn status() -> Value {
    json!({ "wired": true, "provider": "met.no" })
}
