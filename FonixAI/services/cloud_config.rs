// Port of FONIX-GEN1/Fonix/services/cloud-config.js.
//
// Retired cloud config: account, licence, plans, telemetry and updates now go
// through the Fonix website Worker backed by Neon. These stay so older callers
// degrade gracefully (empty value = that cloud feature is off).

pub fn supabase_url() -> &'static str {
    ""
}

pub fn supabase_anon_key() -> &'static str {
    ""
}

pub fn is_configured() -> bool {
    false
}

pub fn supabase_realtime_url() -> &'static str {
    ""
}
