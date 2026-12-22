// Port of FONIX-GEN1/Fonix/main/ipc/world-feed-handlers.js, wired to the real
// service (services/world_feed.rs) instead of a not-ported stub.
// The JS `world-feed:updated` broadcast and the thumbnails stay unported: the
// Rust get() answers synchronously and there is no image resize.

use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use crate::services::world_feed::{self, Timings, WorldFeed};

static FEED: OnceLock<Mutex<WorldFeed>> = OnceLock::new();

fn feed() -> &'static Mutex<WorldFeed> {
    FEED.get_or_init(|| {
        Mutex::new(WorldFeed::new(
            Some(crate::data_dir().join("world-feed.json")),
            Timings::default(),
        ))
    })
}

pub fn handle(channel: &str, args: &[Value]) -> Option<Value> {
    if !channel.starts_with("world-feed:") {
        return None;
    }
    let arg = args.first().cloned().unwrap_or(Value::Null);
    let mut feed = feed().lock().unwrap_or_else(|e| e.into_inner());
    Some(match channel {
        "world-feed:get" => {
            let force = arg.get("force").and_then(Value::as_bool).unwrap_or(false);
            feed.get(force, world_feed::now_ms())
        }
        "world-feed:open" => {
            let url = arg.as_str().unwrap_or("");
            if url.is_empty() || !feed.open(url) {
                json!({ "ok": false, "error": "Link is not in the current feed" })
            } else {
                match crate::open_url(url) {
                    Ok(()) => json!({ "ok": true }),
                    Err(error) => json!({ "ok": false, "error": error }),
                }
            }
        }
        _ => json!({ "ok": false, "error": "unknown_channel" }),
    })
}
