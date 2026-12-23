// Port of FONIX-GEN1/Fonix/main/ipc/index.js: the registrar.
// The host dispatcher calls this for channels it does not implement itself.
// skills_handlers is wired directly by the host dispatcher.

use serde_json::Value;

use super::{
    app_handlers, awareness_handlers, computer_handlers, facelock_handlers, file_memory_handlers,
    memory_handlers, neon_handlers, onboarding_handlers, routine_handlers,
    system_handlers, tutorial_handlers, visual_memory_handlers,
    weather_handlers, whatsapp_handlers, world_feed_handlers,
};

pub fn dispatch(channel: &str, args: &[Value]) -> Option<Value> {
    app_handlers::handle(channel, args)
        .or_else(|| system_handlers::handle(channel))
        .or_else(|| memory_handlers::handle(channel, args))
        .or_else(|| file_memory_handlers::handle(channel, args))
        .or_else(|| routine_handlers::handle(channel))
        .or_else(|| awareness_handlers::handle(channel))
        .or_else(|| computer_handlers::handle(channel))
        .or_else(|| facelock_handlers::handle(channel, args))
        .or_else(|| neon_handlers::handle(channel, args))
        .or_else(|| tutorial_handlers::handle(channel))
        .or_else(|| visual_memory_handlers::handle(channel, args))
        .or_else(|| weather_handlers::handle(channel, args))
        .or_else(|| world_feed_handlers::handle(channel, args))
        .or_else(|| whatsapp_handlers::handle(channel))
        .or_else(|| onboarding_handlers::handle(channel))
        .or_else(|| {
            let arg = args.first().cloned().unwrap_or(Value::Null);
            crate::services::desktop_manager::handle(channel, &arg)
        })
}
