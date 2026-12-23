'use strict';

// Apply SQL migrations for the Neon integration (Lakebase Postgres).
// Uses the DIRECT connection string: pooled connections are for app traffic.
//
// Applies both migration folders, tracked in _fonix_neon_migrations:
//   FonixAI/services/neon/migrations   Rust host services
//   website/neon/migrations           website Worker backend
//
//   node scripts/neon-migrate.js
//
// Needs pg (and optionally dotenv): cd scripts && npm install pg dotenv

const fs = require('fs');
const path = require('path');

let Client;
try {
  ({ Client } = require('pg'));
} catch {
  console.error('[neon-migrate] pg is not installed. Run: cd scripts && npm install pg dotenv');
  process.exit(2);
}

try { require('dotenv').config({ path: path.join(__dirname, '..', '.env'), quiet: true }); } catch { /* optional */ }

const ROOT = path.join(__dirname, '..');

// The website project is normally website/. It has been renamed at least once,
// so fall back to the sibling folder that looks like it (neon/ + worker/).
function websiteDir() {
  const direct = path.join(ROOT, 'website');
  if (fs.existsSync(path.join(direct, 'neon', 'migrations'))) return direct;
  for (const entry of fs.readdirSync(ROOT, { withFileTypes: true })) {
    if (!entry.isDirectory() || entry.name === 'node_modules' || entry.name === 'target') continue;
    const candidate = path.join(ROOT, entry.name);
    if (fs.existsSync(path.join(candidate, 'neon', 'migrations')) && fs.existsSync(path.join(candidate, 'worker'))) return candidate;
  }
  return direct;
}

const MIGRATIONS = [
  { dir: path.join(ROOT, 'FonixAI', 'services', 'neon', 'migrations'), prefix: '' },
  { dir: path.join(websiteDir(), 'neon', 'migrations'), prefix: 'website/' },
];

async function main() {
  const raw = process.env.DATABASE_URL_UNPOOLED || process.env.DATABASE_URL || '';
  if (!raw) throw new Error('DATABASE_URL_UNPOOLED / DATABASE_URL is not set (run neon deploy first)');
  const connectionString = raw.replace('sslmode=require', 'sslmode=verify-full');

  const client = new Client({ connectionString });
  await client.connect();
  try {
    await client.query(
      'create table if not exists _fonix_neon_migrations (version text primary key, applied_at timestamptz not null default now())'
    );
    const applied = new Set(
      (await client.query('select version from _fonix_neon_migrations')).rows.map((row) => row.version)
    );
    for (const { dir, prefix } of MIGRATIONS) {
      if (!fs.existsSync(dir)) continue;
      const files = fs.readdirSync(dir).filter((file) => file.endsWith('.sql')).sort();
      for (const file of files) {
        const version = prefix + file;
        if (applied.has(version)) {
          console.log(`[neon-migrate] skip ${version}`);
          continue;
        }
        console.log(`[neon-migrate] apply ${version}`);
        const sql = fs.readFileSync(path.join(dir, file), 'utf8');
        await client.query('begin');
        try {
          await client.query(sql);
          await client.query('insert into _fonix_neon_migrations (version) values ($1)', [version]);
          await client.query('commit');
        } catch (error) {
          await client.query('rollback');
          throw error;
        }
      }
    }
    console.log('[neon-migrate] up to date');
  } finally {
    await client.end();
  }
}

main().catch((error) => {
  console.error('[neon-migrate] failed:', (error && error.message) || error);
  process.exitCode = 1;
});
