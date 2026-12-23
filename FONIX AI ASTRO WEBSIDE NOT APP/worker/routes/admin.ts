// /api/admin/*  — admin panel API.
//
// Authorisation, two layers:
//   1. A valid Neon Auth session (cookie, re-validated with the Auth server) or a
//      device-token Bearer session (desktop app).
//   2. The signed-in email must be in ADMIN_EMAILS (allow-list).
// Every database call runs over the Worker's own Postgres connection, so the
// Worker code is the only SQL author; public.admins mirrors the allow-list for
// display. State-changing calls also require a same-site Origin (CSRF) and are
// written to public.admin_audit_log.

import { b64encode, fail, isSameSiteRequest, json, readJson, hex, type Env } from '../lib/http';
import { cmpVersion, isVersion } from '../lib/semver';
import { getBearerSession, getSession, isAdmin, publicUser, type Session } from '../lib/session';
import { oneAs, sqlAs, type Identity } from '../lib/neon';
import { normalizeStored } from '../lib/plan-config';

type Obj = Record<string, unknown>;
const MAX_UPLOAD = 40 * 1024 * 1024;

/** Admin database work runs with an explicit admin identity in the same transaction. */
const ident = (s: Session): Identity => ({ userId: s.user.id, isAdmin: true });

const isObj = (v: unknown): v is Obj => Boolean(v) && typeof v === 'object' && !Array.isArray(v);
const strField = (v: unknown, max: number): string | null => (typeof v === 'string' ? v.trim().slice(0, max) : null);
const httpsUrl = (v: unknown): string | null => {
  if (typeof v !== 'string') return null;
  const s = v.trim();
  try { return new URL(s).protocol === 'https:' && s.length <= 2048 ? s : null; } catch { return null; }
};
const pct = (v: unknown): number | null => {
  const n = Number(v);
  return Number.isInteger(n) && n >= 0 && n <= 100 ? n : null;
};
const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

class ValidationError extends Error {}

function need<T>(v: T | null | undefined, msg: string): T {
  if (v === null || v === undefined || v === '') throw new ValidationError(msg);
  return v;
}

// ----------------------------------------------------------------- input mapping
function releaseRow(b: Obj, partial: boolean): Obj {
  const row: Obj = {};
  const has = (k: string) => b[k] !== undefined;
  if (!partial || has('version')) {
    const v = strField(b.version, 40);
    if (!isVersion(v)) throw new ValidationError('Version must look like 1.2.3 (optionally -beta.1).');
    row.version = v;
  }
  if (has('platform')) row.platform = need(['win32', 'darwin', 'linux'].includes(String(b.platform)) ? b.platform : null, 'Unknown platform.');
  if (has('channel')) row.channel = need(['stable', 'beta'].includes(String(b.channel)) ? b.channel : null, 'Unknown channel.');
  if (has('notes')) row.notes = strField(b.notes, 20000) ?? '';
  if (!partial || has('download_url')) row.download_url = need(httpsUrl(b.download_url), 'Download URL must be an https:// link (e.g. a GitHub release asset).');
  if (has('release_page_url')) row.release_page_url = b.release_page_url ? need(httpsUrl(b.release_page_url), 'Release page URL must be https://.') : null;
  if (has('file_name')) row.file_name = strField(b.file_name, 200) || null;
  if (has('size_bytes')) row.size_bytes = b.size_bytes === null || b.size_bytes === '' ? null : need(Number.isFinite(Number(b.size_bytes)) && Number(b.size_bytes) >= 0 ? Math.floor(Number(b.size_bytes)) : null, 'Invalid size.');
  if (has('sha256')) {
    const s = b.sha256 === null || b.sha256 === '' ? null : String(b.sha256).trim().toLowerCase();
    if (s !== null && !/^[0-9a-f]{64}$/.test(s)) throw new ValidationError('SHA-256 must be 64 hex characters.');
    row.sha256 = s;
  }
  if (has('mandatory')) row.mandatory = b.mandatory === true;
  if (has('min_supported_version')) {
    const m = b.min_supported_version === null || b.min_supported_version === '' ? null : strField(b.min_supported_version, 40);
    if (m !== null && !isVersion(m)) throw new ValidationError('Minimum supported version must look like 1.2.3.');
    row.min_supported_version = m;
  }
  if (has('rollout_percent')) row.rollout_percent = need(pct(b.rollout_percent), 'Rollout must be a whole number 0-100.');
  if (has('published')) row.published = b.published === true;
  return row;
}

function dynamicRow(b: Obj, partial: boolean): Obj {
  const row: Obj = {};
  const has = (k: string) => b[k] !== undefined;
  if (!partial || has('version')) {
    const v = strField(b.version, 40);
    if (!isVersion(v)) throw new ValidationError('Patch version must look like 1.2.3.');
    row.version = v;
  }
  if (has('channel')) row.channel = need(['stable', 'beta'].includes(String(b.channel)) ? b.channel : null, 'Unknown channel.');
  if (has('patch_kind')) row.patch_kind = need(['ui-bundle', 'js-patch'].includes(String(b.patch_kind)) ? b.patch_kind : null, 'Unknown patch kind.');
  if (!partial || has('target_min_app')) {
    const v = strField(b.target_min_app, 40);
    if (!isVersion(v)) throw new ValidationError('Minimum app version must look like 1.0.0.');
    row.target_min_app = v;
  }
  if (has('target_max_app')) {
    const v = b.target_max_app === null || b.target_max_app === '' ? null : strField(b.target_max_app, 40);
    if (v !== null && !isVersion(v)) throw new ValidationError('Maximum app version must look like 1.0.9.');
    row.target_max_app = v;
  }
  if (has('bundle_path')) row.bundle_path = b.bundle_path ? need(/^[A-Za-z0-9][A-Za-z0-9._\-/]{0,299}$/.test(String(b.bundle_path)) && !String(b.bundle_path).includes('..') ? String(b.bundle_path) : null, 'Invalid bundle path.') : null;
  if (has('bundle_url')) row.bundle_url = b.bundle_url ? need(httpsUrl(b.bundle_url), 'Bundle URL must be https://.') : null;
  if (!partial || has('sha256')) {
    const s = String(b.sha256 || '').trim().toLowerCase();
    if (!/^[0-9a-f]{64}$/.test(s)) throw new ValidationError('SHA-256 must be 64 hex characters.');
    row.sha256 = s;
  }
  if (has('size_bytes')) row.size_bytes = b.size_bytes === null || b.size_bytes === '' ? null : Math.max(0, Math.floor(Number(b.size_bytes)) || 0);
  if (has('notes')) row.notes = strField(b.notes, 20000) ?? '';
  if (has('rollout_percent')) row.rollout_percent = need(pct(b.rollout_percent), 'Rollout must be a whole number 0-100.');
  if (has('enabled')) row.enabled = b.enabled === true;
  if (has('kill_switch')) row.kill_switch = b.kill_switch === true;
  if (!partial && !row.bundle_path && !row.bundle_url) throw new ValidationError('Upload a bundle or give a bundle URL.');
  return row;
}

// ---------------------------------------------------------------------- helpers

/** Map a Postgres/Neon driver error onto the panel's error contract. */
function dbError(e: unknown): Response {
  const err = isObj(e) ? e : {};
  const code = String(err.code || '');
  const raw = String(err.message || 'Database error');
  let message = raw;
  if (code === '23505') message = 'That version already exists for this platform/channel.';
  else if (code === '23514') message = /published_needs_sha/.test(raw) ? 'A published release needs its SHA-256 checksum.' : `Rejected by a database check: ${raw}`;
  else if (code === '42P01') message = 'A database table is missing. Apply the Neon migrations first (see neon/migrations).';
  else if (code === '42883') message = 'NOT_SET_UP: a database function is missing. Apply neon/migrations/0001_fonix_schema.sql.';
  else if (code === '42501') message = 'The database refused this action.';
  const status = code === '23505' || code === '23514' ? 409 : code === '42P01' || code === '42883' ? 503 : 502;
  return fail(status, code || 'db_error', message);
}

async function audit(env: Env, s: Session, action: string, targetType: string, targetId: string | null, before: unknown, after: unknown) {
  await sqlAs(
    env,
    ident(s),
    `insert into public.admin_audit_log (admin_email, admin_user_id, action, target_type, target_id, before_json, after_json)
     values ($1, $2, $3, $4, $5, $6::jsonb, $7::jsonb)`,
    [s.user.email, s.user.id, action, targetType, targetId, before === undefined ? null : JSON.stringify(before), after === undefined ? null : JSON.stringify(after)],
  );
}

const oneRow = (rows: unknown): Obj | null => (Array.isArray(rows) && isObj(rows[0]) ? (rows[0] as Obj) : null);

/** Columns the admin API may write. Everything else in a mapped row is dropped. */
const TABLE_COLUMNS: Record<string, string[]> = {
  releases: ['version', 'platform', 'channel', 'notes', 'download_url', 'release_page_url', 'file_name', 'size_bytes', 'sha256', 'mandatory', 'min_supported_version', 'rollout_percent', 'published', 'published_at', 'created_by'],
  dynamic_updates: ['version', 'channel', 'patch_kind', 'target_min_app', 'target_max_app', 'bundle_path', 'bundle_url', 'sha256', 'size_bytes', 'notes', 'rollout_percent', 'enabled', 'kill_switch', 'published_at', 'created_by'],
};

function insertStatement(table: string, row: Obj): { text: string; params: unknown[] } {
  const cols = Object.keys(row).filter((c) => TABLE_COLUMNS[table].includes(c));
  const params = cols.map((c) => row[c]);
  return { text: `insert into public.${table} (${cols.join(', ')}) values (${cols.map((_, i) => `$${i + 1}`).join(', ')}) returning *`, params };
}

function updateStatement(table: string, id: string, row: Obj): { text: string; params: unknown[] } {
  const cols = Object.keys(row).filter((c) => TABLE_COLUMNS[table].includes(c));
  const params = cols.map((c) => row[c]);
  const sets = cols.map((c, i) => `${c} = $${i + 1}`);
  if (TABLE_COLUMNS[table].includes('updated_at')) sets.push('updated_at = now()');
  return { text: `update public.${table} set ${sets.join(', ')} where id = $${params.length + 1} returning *`, params: [...params, id] };
}

/** Generic list/create/patch/delete for a table with a uuid id. */
async function crud(
  env: Env, s: Session, req: Request, table: string, id: string | null, label: string,
  mapRow: (b: Obj, partial: boolean) => Obj, order: string,
): Promise<Response> {
  if (req.method === 'GET' && !id) {
    const items = await sqlAs(env, ident(s), `select * from public.${table} order by ${order} limit 300`);
    return json({ ok: true, items });
  }
  if (req.method === 'POST' && !id) {
    const body = await readJson<Obj>(req);
    if (!body) return fail(400, 'bad_request', 'Invalid body.');
    const row = mapRow(body, false);
    row.created_by = s.user.email;
    if (row.published === true || row.enabled === true) row.published_at = new Date().toISOString();
    const { text, params } = insertStatement(table, row);
    const created = oneRow(await sqlAs(env, ident(s), text, params));
    await audit(env, s, `${label}.create`, table, String(created?.id ?? ''), null, created);
    return json({ ok: true, item: created }, 201);
  }
  if (id && !UUID_RE.test(id)) return fail(400, 'bad_request', 'Bad id.');
  if (!id) return fail(404, 'not_found', 'Not found.');
  const prev = oneRow(await sqlAs(env, ident(s), `select * from public.${table} where id = $1 limit 1`, [id]));
  if (!prev) return fail(404, 'not_found', 'Not found.');

  if (req.method === 'PATCH') {
    const body = await readJson<Obj>(req);
    if (!body) return fail(400, 'bad_request', 'Invalid body.');
    const row = mapRow(body, true);
    if (!Object.keys(row).length) return fail(400, 'bad_request', 'Nothing to change.');
    // Withdrawing via the kill switch also disables the patch.
    if (table === 'dynamic_updates' && row.kill_switch === true) row.enabled = false;
    if ((row.published === true || row.enabled === true) && !prev.published_at) row.published_at = new Date().toISOString();
    if (table === 'dynamic_updates' && row.enabled === true && prev.kill_switch === true && row.kill_switch === undefined) {
      return fail(409, 'killed', 'This patch was killed. Restore it first (clear the kill switch) or publish a new version.');
    }
    const { text, params } = updateStatement(table, id, row);
    const after = oneRow(await sqlAs(env, ident(s), text, params));
    const action = row.kill_switch === true ? `${label}.kill` : `${label}.update`;
    await audit(env, s, action, table, id, prev, after);
    return json({ ok: true, item: after });
  }
  if (req.method === 'DELETE') {
    if (prev.published_at && (prev.published === true || prev.enabled === true)) {
      return fail(409, 'still_live', 'Unpublish / disable it first, then delete.');
    }
    await sqlAs(env, ident(s), `delete from public.${table} where id = $1`, [id]);
    await audit(env, s, `${label}.delete`, table, id, prev, null);
    return json({ ok: true });
  }
  return fail(405, 'method_not_allowed');
}

// ------------------------------------------------------------------- handlers
async function upload(env: Env, s: Session, req: Request, url: URL): Promise<Response> {
  const version = url.searchParams.get('version') || '';
  const channel = url.searchParams.get('channel') || 'stable';
  const name = (url.searchParams.get('name') || 'bundle.zip').replace(/[^A-Za-z0-9._-]/g, '_').slice(0, 100) || 'bundle.zip';
  if (!isVersion(version)) return fail(400, 'bad_request', 'Set the patch version first (e.g. 1.0.3).');
  if (!['stable', 'beta'].includes(channel)) return fail(400, 'bad_request', 'Unknown channel.');
  const declared = Number(req.headers.get('content-length') || 0);
  if (declared > MAX_UPLOAD) return fail(413, 'too_large', 'Bundle is larger than 40 MB.');
  const buf = await req.arrayBuffer();
  if (!buf.byteLength) return fail(400, 'bad_request', 'Empty file.');
  if (buf.byteLength > MAX_UPLOAD) return fail(413, 'too_large', 'Bundle is larger than 40 MB.');
  const sha256 = hex(await crypto.subtle.digest('SHA-256', buf));
  const path = `${channel}/${version}/${name}`;
  const mime = name.endsWith('.zip') ? 'application/zip' : name.endsWith('.js') ? 'application/javascript' : 'application/octet-stream';
  const inserted = oneRow(await sqlAs(
    env,
    ident(s),
    `insert into public.bundle_files (path, data_b64, content_type, sha256, size_bytes)
     values ($1, $2, $3, $4, $5) on conflict (path) do nothing returning path`,
    [path, b64encode(new Uint8Array(buf)), mime, sha256, buf.byteLength],
  ));
  if (!inserted) return fail(409, 'exists', 'A file with this version/name already exists. Use a new version (bundles are immutable).');
  await audit(env, s, 'dynamic.upload', 'bundle_files', path, null, { sha256, sizeBytes: buf.byteLength });
  return json({ ok: true, bundle_path: path, sha256, size_bytes: buf.byteLength });
}

async function overview(env: Env, s: Session): Promise<Response> {
  const counts = await oneAs<Record<string, number>>(
    env,
    ident(s),
    `select
       (select count(*) from public.releases)::int as rel,
       (select count(*) from public.releases where published)::int as rel_pub,
       (select count(*) from public.dynamic_updates)::int as dyn,
       (select count(*) from public.dynamic_updates where enabled and not kill_switch)::int as dyn_on,
       (select count(*) from public.feedback where status in ('new','in_progress'))::int as fb_new,
       (select count(*) from public.entitlements where status in ('active','trialing','lifetime'))::int as ent_active,
       (select count(*) from public.app_open_events where opened_at >= now() - interval '7 days')::int as opens7`,
  );
  const latest = await sqlAs<{ version: string }>(
    env, ident(s), "select version from public.releases where published and platform = 'win32' and channel = 'stable' limit 100",
  );
  const versions = latest.map((x) => x.version).sort(cmpVersion);
  let stats: Obj | null = null;
  try {
    stats = (await oneAs<{ o: Obj }>(env, ident(s), 'select public.fonix_admin_overview_stats() as o'))?.o ?? null;
  } catch { /* migration missing: the panel shows a hint */ }
  return json({
    ok: true,
    releases: { total: counts?.rel ?? 0, published: counts?.rel_pub ?? 0, latestStable: versions.length ? versions[versions.length - 1] : null },
    dynamic: { total: counts?.dyn ?? 0, live: counts?.dyn_on ?? 0 },
    feedbackNew: counts?.fb_new ?? 0,
    activeEntitlements: counts?.ent_active ?? 0,
    appOpens7d: counts?.opens7 ?? 0,
    stats,
    statsMissing: !stats,
  });
}

const USER_COLS = 'id,email,display_name,created_at,last_sign_in_at,provider,plan,status,period_end,license_id,license_hint,license_status,license_expires_at,license_days_left,bound_device_id,device_name,last_open_at,last_device_id,last_app_version';

async function users(env: Env, s: Session, url: URL): Promise<Response> {
  const q = (url.searchParams.get('q') || '').replace(/[*,()%\\"'_]/g, '').trim().slice(0, 100);
  try {
    const row = await oneAs<{ list: Obj[] }>(env, ident(s), 'select public.fonix_admin_list_users($1, $2, $3) as list', [q || null, 100, 0]);
    const list = Array.isArray(row?.list) ? row!.list : [];
    return json({ ok: true, rich: true, users: list.map((u) => ({ ...u, entitlement: { plan: u.plan, status: u.status, period_end: u.period_end } })) });
  } catch (e) {
    return dbError(e);
  }
}

async function userLicenses(env: Env, s: Session, userId: string): Promise<Response> {
  if (!UUID_RE.test(userId)) return fail(400, 'bad_request', 'Bad user id.');
  const items = await sqlAs(
    env,
    ident(s),
    `select id, key_hint, status, plan, note, email, email as customer_email, device_name, device_id,
            device_id as bound_device_id, duration_days, expires_at, activated_at, revoked_at, created_at
       from public.license_keys where user_id = $1 order by created_at desc limit 50`,
    [userId],
  );
  return json({ ok: true, items }, 200, { 'cache-control': 'no-store' });
}

async function setEntitlement(env: Env, s: Session, req: Request, userId: string): Promise<Response> {
  if (!UUID_RE.test(userId)) return fail(400, 'bad_request', 'Bad user id.');
  const b = await readJson<Obj>(req);
  if (!b) return fail(400, 'bad_request', 'Invalid body.');
  const plan = typeof b.plan === 'string' && /^[a-z0-9_-]{1,32}$/.test(b.plan) ? b.plan : null;
  const status = ['active', 'trialing', 'lifetime', 'canceled', 'expired', 'revoked', 'none'].includes(String(b.status)) ? String(b.status) : null;
  if (!plan || !status) return fail(400, 'bad_request', 'Plan and status are required.');
  let periodEnd: string | null = null;
  if (b.period_end) {
    const t = Date.parse(String(b.period_end));
    if (Number.isNaN(t)) return fail(400, 'bad_request', 'Invalid period end date.');
    periodEnd = new Date(t).toISOString();
  }
  const before = oneRow(await sqlAs(env, ident(s), 'select * from public.entitlements where user_id = $1 limit 1', [userId]));
  const row = oneRow(await sqlAs(
    env,
    ident(s),
    `insert into public.entitlements (user_id, plan, status, period_end, updated_at)
     values ($1, $2, $3, $4, now())
     on conflict (user_id) do update set plan = excluded.plan, status = excluded.status, period_end = excluded.period_end, updated_at = now()
     returning *`,
    [userId, plan, status, periodEnd],
  ));
  await audit(env, s, 'entitlement.set', 'entitlements', userId, before, row);
  return json({ ok: true, entitlement: row });
}

async function settings(env: Env, s: Session, req: Request): Promise<Response> {
  if (req.method === 'GET') {
    const row = await oneAs(env, ident(s), 'select * from public.update_settings where id = 1');
    return json({ ok: true, settings: row });
  }
  if (req.method !== 'PATCH') return fail(405, 'method_not_allowed');
  const b = await readJson<Obj>(req);
  if (!b) return fail(400, 'bad_request', 'Invalid body.');
  const sets: string[] = ['updated_at = now()', 'updated_by = $1'];
  const params: unknown[] = [s.user.email];
  if (b.exe_updates_enabled !== undefined) { params.push(b.exe_updates_enabled === true); sets.push(`exe_updates_enabled = $${params.length}`); }
  if (b.dynamic_updates_enabled !== undefined) { params.push(b.dynamic_updates_enabled === true); sets.push(`dynamic_updates_enabled = $${params.length}`); }
  if (b.message !== undefined) { params.push(b.message ? strField(b.message, 500) : null); sets.push(`message = $${params.length}`); }
  const before = await oneAs(env, ident(s), 'select * from public.update_settings where id = 1');
  const row = await oneAs(env, ident(s), `update public.update_settings set ${sets.join(', ')} where id = 1 returning *`, params);
  await audit(env, s, 'settings.update', 'update_settings', '1', before, row);
  return json({ ok: true, settings: row });
}

async function readPaymentPayload(env: Env, identity: Identity): Promise<{ exists: boolean; payload: Obj }> {
  const row = await oneAs<{ payload: Obj }>(env, identity, "select payload from public.payment_config where id = 'default'");
  return { exists: Boolean(row), payload: isObj(row?.payload) ? row!.payload : {} };
}

async function writePaymentPayload(env: Env, identity: Identity, payload: Obj): Promise<void> {
  await sqlAs(
    env,
    identity,
    `insert into public.payment_config (id, payload, updated_at) values ('default', $1::jsonb, now())
     on conflict (id) do update set payload = excluded.payload, updated_at = now()`,
    [JSON.stringify(payload)],
  );
}

/** Plan, payment methods and support email, stored in payment_config.payload (id 'default'). Other payload keys are preserved. */
async function planConfig(env: Env, s: Session, req: Request): Promise<Response> {
  const { payload } = await readPaymentPayload(env, ident(s));
  if (req.method === 'GET') return json({ ok: true, config: normalizeStored(payload), methodsKnown: true });
  if (req.method !== 'PUT') return fail(405, 'method_not_allowed');
  const b = await readJson<Obj>(req, 64 * 1024);
  if (!b) return fail(400, 'bad_request', 'Invalid body.');
  const next = normalizeStored(b);
  const price = (next.plan as Obj).price;
  if (price !== '' && !(typeof price === 'number') && !/^\d+(\.\d{1,2})?$/.test(String(price))) throw new ValidationError('Price must be a number like 49 or 49.99.');
  if (typeof b.supportEmail === 'string' && b.supportEmail.trim() && !next.supportEmail) throw new ValidationError('Support email is not valid.');
  const merged: Obj = { ...payload, plan: next.plan, payments: next.payments, supportEmail: next.supportEmail };
  await writePaymentPayload(env, ident(s), merged);
  await audit(env, s, 'plan_config.update', 'payment_config', 'default',
    { plan: payload.plan ?? null, payments: payload.payments ?? null, supportEmail: payload.supportEmail ?? null },
    { plan: merged.plan, payments: merged.payments, supportEmail: merged.supportEmail });
  return json({ ok: true, config: normalizeStored(merged) });
}

/** Drop anything hash-like before data leaves the Worker. */
function noHashes(v: unknown): unknown {
  if (Array.isArray(v)) return v.map(noHashes);
  if (isObj(v)) {
    const o: Obj = {};
    for (const [k, x] of Object.entries(v)) if (!/hash|secret|salt/i.test(k)) o[k] = noHashes(x);
    return o;
  }
  return v;
}
const LICENSE_ID_RE = /^([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|\d{1,18})$/i;
const asJson = (v: unknown): unknown => {
  if (Array.isArray(v)) return v.map(asJson);
  if (isObj(v)) {
    const o: Obj = {};
    for (const [k, x] of Object.entries(v)) o[k] = asJson(x);
    return o;
  }
  return v;
};

/** License keys (one device per key). All logic lives in Postgres functions; plaintext keys are shown once and never audited. */
async function licensesAdmin(env: Env, s: Session, req: Request, id: string | null, sub: string | null): Promise<Response> {
  const noStore = { 'cache-control': 'no-store' };
  if (!id) {
    if (req.method === 'GET') {
      const row = await oneAs<{ items: unknown }>(env, ident(s), 'select public.fonix_admin_list_licenses() as items');
      return json({ ok: true, items: noHashes(asJson(row?.items ?? [])) }, 200, noStore);
    }
    if (req.method !== 'POST') return fail(405, 'method_not_allowed');
    const b = await readJson<Obj>(req, 8 * 1024);
    if (!b) return fail(400, 'bad_request', 'Invalid body.');
    const n = Number(b.count);
    if (!Number.isInteger(n) || n < 1 || n > 100) throw new ValidationError('Count must be a whole number from 1 to 100.');
    const plan = need(strField(b.plan, 40), 'Plan is required.');
    if (!['monthly', 'yearly', 'lifetime'].includes(plan)) throw new ValidationError('Plan must be monthly, yearly or lifetime.');
    const note = strField(b.note, 300) || null;
    const email = strField(b.email, 320) || null;
    if (email && !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email)) throw new ValidationError('Customer email is not valid.');
    const deviceId = strField(b.deviceId, 128) || null;
    if (deviceId && !/^[A-Za-z0-9][A-Za-z0-9._:-]{5,127}$/.test(deviceId)) throw new ValidationError('Device ID format is not valid (6-128 letters, numbers, . _ : -).');
    if (deviceId && n !== 1) throw new ValidationError('A device-bound key must be created one at a time.');
    let durationDays: number | null = null;
    if (b.durationDays !== null && b.durationDays !== undefined && b.durationDays !== '') {
      durationDays = Number(b.durationDays);
      if (!Number.isInteger(durationDays) || durationDays < 1 || durationDays > 3650) throw new ValidationError('Duration must be 1-3650 days, or Lifetime.');
    }
    const row = await oneAs<{ keys: unknown }>(
      env,
      ident(s),
      'select public.fonix_admin_create_keys($1, $2, $3, $4, $5, $6, $7) as keys',
      [n, plan, note, deviceId, email, durationDays, s.user.email],
    );
    await audit(env, s, 'license.create', 'license_keys', null, null, { count: n, plan, note, deviceId, email, durationDays });
    return json({ ok: true, keys: noHashes(asJson(row?.keys ?? [])), shownOnce: true }, 200, noStore);
  }
  if (!LICENSE_ID_RE.test(id)) return fail(400, 'bad_request', 'Invalid license id.');
  if (req.method !== 'POST') return fail(405, 'method_not_allowed');
  const numericId = Number(id);
  if (!Number.isSafeInteger(numericId)) return fail(400, 'bad_request', 'Invalid license id.');
  if (sub === 'extend') {
    const b = await readJson<Obj>(req, 1024);
    const days = Number(b?.days);
    if (!Number.isInteger(days) || days < 1 || days > 3650) throw new ValidationError('Days must be a whole number from 1 to 3650.');
    const row = await oneAs<{ o: Obj }>(env, ident(s), 'select public.fonix_admin_extend_license($1, $2) as o', [numericId, days]);
    const o = row?.o ?? {};
    if (o.ok === false) {
      const msg: Record<string, string> = { lifetime: 'This is a lifetime key; there is nothing to extend.', revoked: 'Revoked keys cannot be extended.', not_found: 'License not found.', user_has_other_license: 'The user already has another active license.' };
      return fail(409, String(o.code || 'extend_failed'), msg[String(o.code)] || 'Could not extend this license.');
    }
    return json({ ok: true, result: noHashes(o) }, 200, noStore);
  }
  const fn = sub === 'revoke' ? 'fonix_admin_revoke_license' : sub === 'reset-device' ? 'fonix_admin_reset_device' : null;
  if (!fn) return fail(404, 'not_found', 'Unknown license action.');
  const row = await oneAs<{ o: unknown }>(env, ident(s), `select public.${fn}($1) as o`, [numericId]);
  await audit(env, s, sub === 'revoke' ? 'license.revoke' : 'license.reset_device', 'license_keys', id, null, null);
  return json({ ok: true, result: noHashes(row?.o ?? null) }, 200, noStore);
}

async function feedbackAdmin(env: Env, s: Session, req: Request, id: string | null): Promise<Response> {
  if (req.method === 'GET') {
    const items = await sqlAs(env, ident(s), 'select * from public.feedback order by created_at desc limit 100');
    return json({ ok: true, items });
  }
  if (req.method === 'PATCH' && id && UUID_RE.test(id)) {
    const b = await readJson<Obj>(req);
    if (!b) return fail(400, 'bad_request', 'Invalid body.');
    const sets: string[] = [];
    const params: unknown[] = [];
    if (b.status !== undefined) {
      if (!['new', 'in_progress', 'resolved', 'spam'].includes(String(b.status))) return fail(400, 'bad_request', 'Unknown status.');
      params.push(b.status); sets.push(`status = $${params.length}`);
    }
    if (b.admin_notes !== undefined) {
      params.push(b.admin_notes ? strField(b.admin_notes, 5000) : null); sets.push(`admin_notes = $${params.length}`);
    }
    if (!sets.length) return fail(400, 'bad_request', 'Nothing to change.');
    params.push(id);
    const item = oneRow(await sqlAs(env, ident(s), `update public.feedback set ${sets.join(', ')} where id = $${params.length} returning *`, params));
    await audit(env, s, 'feedback.update', 'feedback', id, null, item);
    return json({ ok: true, item });
  }
  return fail(405, 'method_not_allowed');
}

// ------------------------------------------------------------ plans & pricing
const PLAN_DEFAULTS: Array<{ code: string; name: string; months: number; durationDays: number | null; priceUsd: number; pricePkr: number }> = [
  { code: 'monthly', name: 'Fonix Monthly', months: 1, durationDays: 30, priceUsd: 0, pricePkr: 0 },
  { code: 'yearly', name: 'Fonix Yearly', months: 12, durationDays: 365, priceUsd: 0, pricePkr: 0 },
  { code: 'lifetime', name: 'Fonix Lifetime', months: 0, durationDays: null, priceUsd: 0, pricePkr: 0 },
];
const num = (v: unknown): number => (typeof v === 'number' && Number.isFinite(v) && v >= 0 ? v : (typeof v === 'string' && /^\d+(\.\d{1,2})?$/.test(v.trim()) ? Number(v) : 0));

/** Exactly three plans (monthly, yearly, lifetime) in the live payload.plans[] shape; anything else (e.g. cloud) is dropped. */
function normalizePlans(input: unknown): Obj[] {
  const list = Array.isArray(input) ? input.filter(isObj) : [];
  return PLAN_DEFAULTS.map((d) => {
    const r = (list.find((x) => x.code === d.code) ?? {}) as Obj;
    const dd = d.code === 'lifetime' ? null : (() => { const n = Number(r.durationDays); return Number.isInteger(n) && n >= 1 && n <= 3650 ? n : d.durationDays; })();
    return {
      code: d.code,
      name: strField(r.name, 80) || d.name,
      badge: strField(r.badge, 40) || '',
      description: strField(r.description, 300) || '',
      features: (Array.isArray(r.features) ? r.features : []).map((f) => strField(f, 140)).filter(Boolean).slice(0, 12),
      enabled: r.enabled === undefined ? true : r.enabled === true,
      months: d.months,
      durationDays: dd,
      priceUsd: num(r.priceUsd),
      pricePkr: num(r.pricePkr),
    };
  });
}

async function plansAdmin(env: Env, s: Session, req: Request): Promise<Response> {
  const { payload } = await readPaymentPayload(env, ident(s));
  const support = isObj(payload.support) ? (payload.support as Obj) : {};
  const view = (p: Obj) => ({ plans: normalizePlans(p.plans), supportEmail: strField((isObj(p.support) ? (p.support as Obj).email : '') || p.supportEmail, 320) || '', whatsapp: strField(isObj(p.support) ? (p.support as Obj).whatsapp : '', 40) || '' });
  if (req.method === 'GET') return json({ ok: true, ...view(payload), hadCloud: Array.isArray(payload.plans) && payload.plans.some((x) => isObj(x) && !['monthly', 'yearly', 'lifetime'].includes(String(x.code)) || (isObj(x) && /cloud/i.test(String(x.name || '')))) });
  if (req.method !== 'PUT') return fail(405, 'method_not_allowed');
  const b = await readJson<Obj>(req, 64 * 1024);
  if (!b) return fail(400, 'bad_request', 'Invalid body.');
  const plans = normalizePlans(b.plans);
  for (const p of plans) {
    const raw = (Array.isArray(b.plans) ? (b.plans as Obj[]).find((x) => isObj(x) && x.code === p.code) : null) as Obj | null;
    if (raw && raw.durationDays !== undefined && raw.durationDays !== null && raw.durationDays !== '' && p.code !== 'lifetime') {
      const n = Number(raw.durationDays);
      if (!Number.isInteger(n) || n < 1 || n > 3650) throw new ValidationError(`${p.name}: duration must be 1-3650 days.`);
    }
    if (raw && ((raw.priceUsd !== undefined && raw.priceUsd !== '' && num(raw.priceUsd) !== Number(raw.priceUsd)) || (raw.pricePkr !== undefined && raw.pricePkr !== '' && num(raw.pricePkr) !== Number(raw.pricePkr)))) {
      throw new ValidationError(`${p.name}: prices must be numbers like 9 or 9.99.`);
    }
  }
  if (!plans.some((p) => p.enabled === true)) throw new ValidationError('Keep at least one plan enabled.');
  const mail = typeof b.supportEmail === 'string' ? b.supportEmail.trim() : '';
  if (mail && !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(mail)) throw new ValidationError('Support email is not valid.');
  const wa = strField(b.whatsapp, 40) || '';
  if (wa && /^[+\d][\d\s-]{5,30}$/.test(wa) === false) throw new ValidationError('WhatsApp number is not valid.');
  const merged: Obj = { ...payload, plans, support: { ...support, email: mail, whatsapp: wa } };
  if (mail || payload.supportEmail !== undefined) merged.supportEmail = mail;
  await writePaymentPayload(env, ident(s), merged);
  await audit(env, s, 'plans.update', 'payment_config', 'default', { plans: payload.plans ?? null, support: payload.support ?? null }, { plans, support: merged.support });
  return json({ ok: true, ...view(merged), hadCloud: false });
}

// ------------------------------------------------------- telemetry, admins
async function telemetryAdmin(env: Env, s: Session): Promise<Response> {
  const counts = await oneAs<Record<string, number>>(
    env,
    ident(s),
    `select
       (select count(*) from public.app_open_events where opened_at >= now() - interval '7 days')::int as opens7,
       (select count(*) from public.app_open_events where opened_at >= now() - interval '1 day')::int as opens1,
       (select count(*) from public.run_events where at >= now() - interval '7 days')::int as runs7,
       (select count(*) from public.run_events where at >= now() - interval '7 days' and status <> 'ok')::int as runs_err7,
       (select count(*) from public.onboarding_step_events where at >= now() - interval '7 days')::int as steps7`,
  );
  const [recentOpens, recentRuns, steps] = await Promise.all([
    sqlAs(env, ident(s), 'select email, device_id, app_version, platform, os_version, opened_at, session_seconds from public.app_open_events order by opened_at desc limit 20'),
    sqlAs(env, ident(s), 'select email, app_version, at, mode, route, status, error_kind, steps, tool_calls, tool_errors, duration_ms from public.run_events order by at desc limit 20'),
    sqlAs(env, ident(s), "select step, at from public.onboarding_step_events where at >= now() - interval '7 days' limit 1000"),
  ]);
  const byStep: Record<string, number> = {};
  for (const x of steps) byStep[String(x.step)] = (byStep[String(x.step)] || 0) + 1;
  return json({
    ok: true,
    opens7d: counts?.opens7 ?? 0, opens24h: counts?.opens1 ?? 0, runs7d: counts?.runs7 ?? 0, runErrors7d: counts?.runs_err7 ?? 0, onboardingSteps7d: counts?.steps7 ?? 0,
    missing: { opens: false, runs: false, onboarding: false },
    recentOpens, recentRuns, onboardingByStep: byStep,
  });
}

async function adminsList(env: Env, s: Session): Promise<Response> {
  const items = await sqlAs(env, ident(s), 'select email, role, active, created_at from public.admins order by created_at asc limit 50');
  return json({ ok: true, items, allowList: (env.ADMIN_EMAILS || '').split(',').map((x) => x.trim()).filter(Boolean).length });
}

// ---------------------------------------------------------------------- router
export async function handleAdmin(req: Request, env: Env, url: URL): Promise<Response | null> {
  if (!url.pathname.startsWith('/api/admin/')) return null;
  const bearer = await getBearerSession(req, env);
  const s = bearer ?? (await getSession(req, env, url));
  const attach = (res: Response) => {
    if (s) for (const c of s.setCookies) res.headers.append('set-cookie', c);
    return res;
  };
  if (!s) return fail(401, 'not_signed_in', 'Sign in required.');
  if (!isAdmin(env, s.user)) return attach(fail(403, 'forbidden', 'This account is not an administrator.'));
  // Bearer requests carry no ambient cookie, so they cannot be CSRF; cookie POSTs must be same-site.
  if (req.method !== 'GET' && !bearer && !isSameSiteRequest(req, url)) return attach(fail(403, 'bad_origin', 'Cross-site request blocked.'));

  const parts = url.pathname.slice('/api/admin/'.length).split('/').filter(Boolean);
  const [res, id, sub] = parts;
  try {
    let out: Response;
    if (res === 'me') out = json({ ok: true, user: publicUser(env, s.user) });
    else if (res === 'overview' && req.method === 'GET') out = await overview(env, s);
    else if (res === 'releases') out = await crud(env, s, req, 'releases', id ?? null, 'release', releaseRow, 'created_at desc');
    else if (res === 'dynamic' && id === 'upload' && req.method === 'POST') out = await upload(env, s, req, url);
    else if (res === 'dynamic') out = await crud(env, s, req, 'dynamic_updates', id ?? null, 'dynamic', dynamicRow, 'created_at desc');
    else if (res === 'settings') out = await settings(env, s, req);
    else if (res === 'users' && id && sub === 'licenses' && req.method === 'GET') out = await userLicenses(env, s, id);
    else if (res === 'users' && req.method === 'GET') out = await users(env, s, url);
    else if (res === 'plans') out = await plansAdmin(env, s, req);
    else if (res === 'telemetry' && req.method === 'GET') out = await telemetryAdmin(env, s);
    else if (res === 'admins' && req.method === 'GET') out = await adminsList(env, s);
    else if (res === 'entitlements' && id && req.method === 'PUT') out = await setEntitlement(env, s, req, id);
    else if (res === 'plan-config') out = await planConfig(env, s, req);
    else if (res === 'licenses') out = await licensesAdmin(env, s, req, id ?? null, sub ?? null);
    else if (res === 'feedback') out = await feedbackAdmin(env, s, req, id ?? null);
    else if (res === 'audit' && req.method === 'GET') {
      out = json({ ok: true, items: await sqlAs(env, ident(s), 'select * from public.admin_audit_log order by created_at desc limit 200') });
    } else out = fail(404, 'not_found', 'Unknown admin route.');
    return attach(out);
  } catch (e) {
    if (e instanceof ValidationError) return attach(fail(400, 'validation', e.message));
    console.error('admin route failed', e);
    return attach(dbError(e));
  }
}
