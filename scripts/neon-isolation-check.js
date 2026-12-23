'use strict';

// Cross-user isolation check for the Fonix Postgres schema.
//
// Runs every probe inside ONE transaction and always ROLLS BACK, so it leaves no
// rows behind. It refuses to run without FONIX_DB_TEST=1: point it at a
// disposable/test branch only, never production.
//
//   $env:FONIX_DB_TEST=1
//   $env:DATABASE_URL_UNPOOLED='postgresql://...test-branch...'
//   node scripts/neon-isolation-check.js
//
// Apply the schema first with `node scripts/neon-migrate.js`.
// Needs pg (and optionally dotenv): cd scripts && npm install pg dotenv

const path = require('path');
const crypto = require('crypto');

let Client, Pool;
try {
  ({ Client, Pool } = require('pg'));
} catch {
  console.error('[isolation] pg is not installed. Run: cd scripts && npm install pg dotenv');
  process.exit(2);
}

try { require('dotenv').config({ path: path.join(__dirname, '..', '.env'), quiet: true }); } catch { /* optional */ }

if (process.env.FONIX_DB_TEST !== '1') {
  console.error('[isolation] Refusing to run: set FONIX_DB_TEST=1 and use a disposable database.');
  process.exit(2);
}

const raw = process.env.DATABASE_URL_UNPOOLED || process.env.DATABASE_URL || '';
if (!raw) {
  console.error('[isolation] DATABASE_URL_UNPOOLED / DATABASE_URL is not set.');
  process.exit(2);
}

let passed = 0;
const failures = [];
function check(name, ok, detail = '') {
  if (ok) { passed += 1; console.log(`PASS  ${name}`); }
  else { failures.push(name); console.log(`FAIL  ${name}${detail ? ' - ' + detail : ''}`); }
}

async function main() {
  const client = new Client({ connectionString: raw.replace('sslmode=require', 'sslmode=verify-full') });
  await client.connect();
  const host = (() => { try { return new URL(raw).hostname; } catch { return 'unknown'; } })();
  console.log(`[isolation] connected to ${host} (transaction will be rolled back)`);

  // Durable rate limit: concurrent callers from separate connections must share one counter.
  const rlKey = `test:rl:${crypto.randomUUID()}`;
  try {
    const pool = new Pool({ connectionString: raw.replace('sslmode=require', 'sslmode=verify-full'), max: 6 });
    const calls = Array.from({ length: 10 }, () =>
      pool.query('select public.fonix_rate_limit($1, 5, 60000) as limited', [rlKey]).then((r) => r.rows[0].limited === true));
    const allowed = (await Promise.all(calls)).filter((limited) => !limited).length;
    check('rate limit: exactly 5 of 10 concurrent calls allowed', allowed === 5, `allowed=${allowed}`);
    const after = await pool.query('select public.fonix_rate_limit($1, 5, 60000) as limited', [rlKey]);
    check('rate limit: next call is limited', after.rows[0].limited === true);
    await pool.query('delete from public.rate_limits where bucket_key = $1', [rlKey]);
    await pool.end();
  } catch (error) {
    check('rate limit: durable counter', false, error.message);
  }

  const userA = crypto.randomUUID();
  const userB = crypto.randomUUID();
  const tokenA = 'fnxd_test_' + crypto.randomBytes(16).toString('hex');
  const tokenB = 'fnxd_test_' + crypto.randomBytes(16).toString('hex');
  const hash = (v) => crypto.createHash('sha256').update(v).digest('hex');
  const keyA = 'FNX-TEST-' + crypto.randomBytes(6).toString('hex').toUpperCase();

  await client.query('begin');
  try {
    // Two users, each with a row that has the SAME kind/id but a different payload.
    await client.query(
      "insert into public.app_data (user_id, kind, id, payload) values ($1, 'notes', 'shared-id', $2::jsonb), ($3, 'notes', 'shared-id', $4::jsonb)",
      [userA, JSON.stringify({ owner: 'A' }), userB, JSON.stringify({ owner: 'B' })],
    );
    const ownA = await client.query("select payload from public.app_data where user_id = $1 and kind = 'notes' and id = 'shared-id'", [userA]);
    check('app_data: user A reads only A', ownA.rows.length === 1 && ownA.rows[0].payload.owner === 'A', JSON.stringify(ownA.rows));
    const ownB = await client.query("select payload from public.app_data where user_id = $1 and kind = 'notes' and id = 'shared-id'", [userB]);
    check('app_data: user B reads only B', ownB.rows.length === 1 && ownB.rows[0].payload.owner === 'B', JSON.stringify(ownB.rows));

    // A licence bound to A must never be reported for B.
    await client.query(
      `insert into public.license_keys (key_hash, key_hint, plan, user_id, device_id, device_name)
       values (public.fonix_key_hash($1), $2, 'monthly', $3, 'device-a', 'PC A')`,
      [keyA, 'FNX-****-****-****-' + keyA.slice(-4), userA],
    );
    const licA = await client.query('select public.fonix_license_status($1, $2) as o', [userA, 'device-a']);
    check('license status: A sees A', licA.rows[0].o && licA.rows[0].o.key_hint === 'FNX-****-****-****-' + keyA.slice(-4), JSON.stringify(licA.rows[0].o));
    const licB = await client.query('select public.fonix_license_status($1, $2) as o', [userB, 'device-b']);
    check('license status: B sees nothing', licB.rows[0].o === null, JSON.stringify(licB.rows[0].o));
    const stolen = await client.query('select public.fonix_activate_license($1, $2, $3, $4) as o', [userB, keyA, 'device-b', 'PC B']);
    check('activation: A key cannot be taken by B', stolen.rows[0].o && stolen.rows[0].o.code === 'key_in_use', JSON.stringify(stolen.rows[0].o));

    // Device tokens are looked up by hash and resolve to their own owner.
    await client.query('insert into public.device_sessions (user_id, token_hash, device_name) values ($1, $2, $3), ($4, $5, $6)', [
      userA, hash(tokenA), 'PC A', userB, hash(tokenB), 'PC B',
    ]);
    const devA = await client.query('select user_id from public.device_sessions where token_hash = $1', [hash(tokenA)]);
    check('device token: hash resolves to A only', devA.rows.length === 1 && devA.rows[0].user_id === userA);
    const cross = await client.query('select user_id from public.device_sessions where token_hash = $1 and user_id = $2', [hash(tokenA), userB]);
    check('device token: B cannot claim A token', cross.rows.length === 0);

    // Session lifecycle: the predicate getBearerSession uses must reject expired,
    // revoked and long-rotated tokens, and rotation must be one-shot.
    const live = 'token_hash = $1 and revoked_at is null'
      + ' and (expires_at is null or expires_at > now())'
      + " and (rotated_at is null or rotated_at > now() - interval '5 minutes')";
    const lifecycle = [
      ['expired', { expires_at: "now() - interval '1 hour'" }],
      ['revoked', { revoked_at: 'now()' }],
      ['rotated long ago', { rotated_at: "now() - interval '10 minutes'", expires_at: "now() + interval '1 day'" }],
    ];
    for (const [label, fields] of lifecycle) {
      const token = 'fnxd_life_' + crypto.randomBytes(8).toString('hex');
      const cols = Object.keys(fields);
      await client.query(
        `insert into public.device_sessions (user_id, token_hash, device_name, ${cols.join(', ')}) values ($1, $2, 'PC', ${cols.map((c) => fields[c]).join(', ')})`,
        [userA, hash(token)],
      );
      const seen = await client.query(`select 1 from public.device_sessions where ${live}`, [hash(token)]);
      check(`device token: ${label} token is refused`, seen.rows.length === 0);
    }
    const rotateToken = 'fnxd_rot_' + crypto.randomBytes(8).toString('hex');
    await client.query('insert into public.device_sessions (user_id, token_hash, device_name) values ($1, $2, $3)', [userA, hash(rotateToken), 'PC']);
    const rotateSql = `update public.device_sessions set rotated_at = now()
      where token_hash = $1 and revoked_at is null and rotated_at is null
        and (expires_at is null or expires_at > now()) returning id`;
    const first = await client.query(rotateSql, [hash(rotateToken)]);
    const replay = await client.query(rotateSql, [hash(rotateToken)]);
    check('device token: rotation happens once (replay cannot mint another)', first.rows.length === 1 && replay.rows.length === 0);
  } finally {
    await client.query('rollback');
    await client.end();
  }
}

main().then(() => {
  console.log(`\n${passed} passed, ${failures.length} failed`);
  process.exit(failures.length ? 1 : 0);
}).catch((error) => {
  console.error('[isolation] crashed:', error && error.message);
  process.exit(1);
});
