'use strict';

// Ported from the Electron project's neon-smoke.js.
//
// The old script required Fonix/services/neon (the Electron JS facade) and ran
// its selfTest() against every Neon service. That facade is now Rust
// (FonixAI/services/neon/) and its self-test reports the network checks as
// unavailable in this host (see neon/index.rs), so this script checks what a
// plain Node script can check honestly:
//
//   1. which Neon services the environment configures (same rules as
//      FonixAI/services/neon/config.rs),
//   2. the Postgres connection and the schema objects shared by the Rust host
//      and the website Worker (read-only),
//   3. the Auth JWKS endpoint when NEON_AUTH_BASE_URL is set.
//
// AI Gateway, Functions and Realtime are reported as configured but are NOT
// exercised. Needs pg (and optionally dotenv):
//
//   cd scripts && npm install pg dotenv
//   node scripts/neon-smoke.js

const path = require('path');

try { require('dotenv').config({ path: path.join(__dirname, '..', '.env'), quiet: true }); } catch { /* optional */ }

const env = (name) => (process.env[name] || '').trim();
const trimSlash = (value) => value.replace(/\/+$/, '');
const services = {
  postgres: Boolean(env('DATABASE_URL')),
  auth: Boolean(trimSlash(env('NEON_AUTH_BASE_URL'))),
  aiGateway: Boolean(trimSlash(env('NEON_AI_GATEWAY_BASE_URL'))) && Boolean(env('NEON_AI_GATEWAY_TOKEN')),
  functions: Boolean(env('NEON_BRANCH_ID')) && Boolean(env('NEON_FUNCTION_HOST_SUFFIX')),
  realtime: Boolean(trimSlash(env('NEON_REALTIME_URL'))) && Boolean(env('NEON_REALTIME_SECRET')),
};

let passed = 0;
const failures = [];
function check(name, ok, detail = '') {
  if (ok) { passed += 1; console.log(`PASS  ${name}`); }
  else { failures.push(name); console.log(`FAIL  ${name}${detail ? ' - ' + detail : ''}`); }
}

function requirePg() {
  try {
    return require('pg');
  } catch {
    check('postgres client available', false, 'pg is not installed (cd scripts && npm install pg dotenv)');
    return null;
  }
}

async function checkPostgres() {
  if (!services.postgres) {
    check('postgres configured', false, 'DATABASE_URL is not set');
    return;
  }
  const pg = requirePg();
  if (!pg) return;

  const raw = env('DATABASE_URL_UNPOOLED') || env('DATABASE_URL');
  const client = new pg.Client({ connectionString: raw.replace('sslmode=require', 'sslmode=verify-full') });
  try {
    await client.connect();
    const info = await client.query('select current_database() as database, current_user as role');
    console.log(`[neon-smoke] postgres connected: ${info.rows[0].database} as ${info.rows[0].role}`);

    const ping = await client.query('select 1 as ok');
    check('postgres: select 1', ping.rows[0].ok === 1);

    for (const table of ['app_data', 'device_sessions', 'license_keys', 'rate_limits']) {
      const r = await client.query('select to_regclass($1) is not null as present', [`public.${table}`]);
      check(`schema: public.${table}`, r.rows[0].present === true);
    }
    for (const fn of ['fonix_rate_limit', 'fonix_key_hash', 'fonix_license_status', 'fonix_activate_license']) {
      const r = await client.query(
        "select count(*)::int as n from pg_proc p join pg_namespace n on n.oid = p.pronamespace where n.nspname = 'public' and p.proname = $1",
        [fn],
      );
      check(`schema: ${fn}()`, r.rows[0].n > 0);
    }
  } catch (error) {
    check('postgres connection', false, error.message);
  } finally {
    await client.end().catch(() => {});
  }
}

async function checkAuth() {
  if (!services.auth) {
    console.log('SKIP  auth (NEON_AUTH_BASE_URL is not set)');
    return;
  }
  const url = trimSlash(env('NEON_AUTH_BASE_URL')) + '/.well-known/jwks.json';
  try {
    const response = await fetch(url, { signal: AbortSignal.timeout(10000) });
    const body = await response.json().catch(() => ({}));
    check('auth: JWKS responds', response.ok && Array.isArray(body.keys) && body.keys.length > 0, `HTTP ${response.status}`);
  } catch (error) {
    check('auth: JWKS responds', false, error.message);
  }
}

(async () => {
  console.log('[neon-smoke] services:', JSON.stringify({ ...services, branch: env('NEON_BRANCH') || null }));
  await checkPostgres();
  await checkAuth();
  for (const name of ['aiGateway', 'functions', 'realtime']) {
    console.log(`SKIP  ${name}: ${services[name] ? 'configured, no check available in this script' : 'not configured'}`);
  }
  console.log(`[neon-smoke] ${passed} passed, ${failures.length} failed`);
  if (failures.length) console.log('[neon-smoke] failed:', failures.join(', '));
  process.exitCode = failures.length ? 1 : 0;
})().catch((error) => {
  console.error('[neon-smoke] crashed:', (error && error.message) || error);
  process.exitCode = 1;
});
