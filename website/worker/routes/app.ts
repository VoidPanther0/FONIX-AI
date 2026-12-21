// Endpoints the desktop app calls (besides Neon Auth itself):
//
//   POST /api/telemetry/app-open     { events: [...] }  -> { success, done: [ids] }
//   POST /api/telemetry/runs         { runs:   [...] }  -> { success, done: [ids] }
//   POST /api/telemetry/onboarding   { steps:  [...] }  -> { success, done: [ids] }
//   POST /api/feedback               { message, category?, email?, appVersion?, os? }
//   GET  /api/config/public          payment config + update switches + server time
//   GET  /api/time                   server clock (the app also reads the Date header)
//   GET  /api/health
//   GET  /api/me/entitlement         Authorization: Bearer <device token>
//
// Telemetry/feedback payloads are validated + allow-listed here, then written
// by SQL functions (see neon/migrations/0001_fonix_schema.sql). Nothing the
// app is documented NEVER to send (prompts, audio, screens, paths, tool args)
// has a field to land in.

import { clientIp, fail, isSameSiteRequest, json, PUBLIC_CORS, readJson, type Env } from '../lib/http';
import { getBearerSession, getSession } from '../lib/session';
import { one, oneAs, rateLimit, sql, sqlAs } from '../lib/neon';
import { publicShape, scrub } from '../lib/plan-config';
import { licenseStatus } from './license';

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const STEP_RE = /^[a-z_]{1,24}$/;
const DETAIL_RE = /^[a-z0-9_]{1,24}$/;
const CHARACTER_RE = /^(female|male)_[a-z_]{1,30}$/;
const MAX_BODY = 256 * 1024;
const MAX_EVENTS = 50;

type Obj = Record<string, unknown>;
const isObj = (v: unknown): v is Obj => Boolean(v) && typeof v === 'object' && !Array.isArray(v);
const str = (v: unknown, max: number): string | undefined =>
  typeof v === 'string' && v ? v.replace(/[\u0000-\u001f]/g, ' ').slice(0, max) : undefined;
const int = (v: unknown, max = 2_000_000_000): number => {
  const n = Math.floor(Number(v));
  return Number.isFinite(n) && n > 0 ? Math.min(n, max) : 0;
};
const iso = (v: unknown): string | undefined => {
  if (typeof v !== 'string') return undefined;
  const t = Date.parse(v);
  return Number.isNaN(t) ? undefined : new Date(t).toISOString();
};
const prune = (o: Obj): Obj => Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined));

function cleanOpen(e: Obj): Obj | null {
  if (typeof e.id !== 'string' || !UUID_RE.test(e.id)) return null;
  if (e.type === 'close') return { id: e.id, type: 'close', sessionSeconds: Math.min(int(e.sessionSeconds), 31_536_000) };
  if (e.type !== 'open') return null;
  return prune({
    id: e.id, type: 'open', email: str(e.email, 320), deviceId: str(e.deviceId, 64), appVersion: str(e.appVersion, 32),
    platform: str(e.platform, 16), osVersion: str(e.osVersion, 64), openedAt: iso(e.openedAt),
  });
}

function cleanRun(e: Obj): Obj | null {
  if (typeof e.id !== 'string' || !UUID_RE.test(e.id)) return null;
  const mode = str(e.mode, 40);
  const status = str(e.status, 40);
  if (!mode || !status) return null;
  const tools = (Array.isArray(e.tools) ? e.tools : []).slice(0, 20)
    .filter((t): t is Obj => isObj(t) && typeof t.name === 'string' && t.name.length > 0)
    .map((t) => ({ name: String(t.name).slice(0, 64), calls: int(t.calls, 100000), errors: int(t.errors, 100000) }));
  return prune({
    id: e.id, email: str(e.email, 320), deviceId: str(e.deviceId, 64), appVersion: str(e.appVersion, 32), at: iso(e.at),
    mode, route: str(e.route, 40), trigger: str(e.trigger, 40), origin: str(e.origin, 40), status,
    errorKind: str(e.errorKind, 40) ?? '',
    steps: int(e.steps, 100000), toolCalls: int(e.toolCalls, 100000), toolErrors: int(e.toolErrors, 100000),
    held: int(e.held, 100000), refused: int(e.refused, 100000), durationMs: int(e.durationMs, 86_400_000 * 2), tools,
  });
}

function cleanStep(e: Obj): Obj | null {
  if (typeof e.id !== 'string' || !UUID_RE.test(e.id)) return null;
  if (typeof e.step !== 'string' || !STEP_RE.test(e.step)) return null;
  const from = typeof e.from === 'string' && STEP_RE.test(e.from) ? e.from : undefined;
  return prune({
    id: e.id, step: e.step, from, fromSeconds: from ? Math.min(int(e.fromSeconds), 21_600) : undefined,
    detail: typeof e.detail === 'string' && DETAIL_RE.test(e.detail) ? e.detail : undefined,
    character: typeof e.character === 'string' && CHARACTER_RE.test(e.character) ? e.character : undefined,
    device: str(e.device ?? e.deviceId, 64), appVersion: str(e.appVersion, 32), at: iso(e.at),
  });
}

async function ingest(req: Request, env: Env, key: 'events' | 'runs' | 'steps', fn: string, clean: (e: Obj) => Obj | null): Promise<Response> {
  if (await rateLimit(env, `ingest:${clientIp(req)}`, 120, 60_000)) return fail(429, 'rate_limited', undefined, PUBLIC_CORS);
  const body = await readJson<Obj>(req, MAX_BODY);
  const list = body && Array.isArray(body[key]) ? (body[key] as unknown[]) : null;
  if (!list) return fail(400, 'bad_request', `Expected { ${key}: [...] }`, PUBLIC_CORS);
  const cleaned = list.slice(0, MAX_EVENTS).filter(isObj).map(clean).filter((x): x is Obj => x !== null);
  // Events that can never be valid are acknowledged so the app drops them (its contract:
  // anything not in `done` is retried).
  const rejected = list.slice(0, MAX_EVENTS)
    .filter((e) => isObj(e) && typeof e.id === 'string' && !cleaned.some((c) => c.id === e.id))
    .map((e) => (e as Obj).id as string);
  if (!cleaned.length) return json({ success: true, done: rejected }, 200, PUBLIC_CORS);

  try {
    const row = await one<{ done: string[] }>(env, `select public.${fn}($1::jsonb) as done`, [JSON.stringify(cleaned)]);
    const done = Array.isArray(row?.done) ? row!.done : [];
    return json({ success: true, done: [...done, ...rejected] }, 200, PUBLIC_CORS);
  } catch (e) {
    console.error('ingest failed', fn, (e as Error)?.message);
    // A 503 makes the app keep the events and retry later.
    return json({ success: false, error: 'ingest_unavailable', done: [] }, 503, PUBLIC_CORS);
  }
}

async function feedback(req: Request, env: Env): Promise<Response> {
  if (await rateLimit(env, `feedback:${clientIp(req)}`, 10, 10 * 60_000)) return fail(429, 'rate_limited', 'Too many messages. Try again later.', PUBLIC_CORS);
  const b = await readJson<Obj>(req, 32 * 1024);
  const nested = b && isObj(b.payload) ? b.payload : b; // the app's old form posts { payload: {...} }
  const message = nested ? str(nested.message ?? nested.text ?? nested.feedback, 5000) : undefined;
  if (!nested || !message) return fail(400, 'bad_request', 'A message is required.', PUBLIC_CORS);
  const email = str(nested.email, 320);
  const row = prune({
    message,
    category: str(nested.category ?? nested.type, 40),
    email: email && /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email) ? email : undefined,
    appVersion: str(nested.appVersion ?? nested.app_version, 32),
    os: str(nested.os, 64),
  });
  let userId: string | null = null;
  try {
    userId = (await getBearerSession(req, env))?.user.id ?? null;
  } catch { /* anonymous feedback is still allowed */ }
  try {
    await sql(env, 'select public.fonix_submit_feedback($1::jsonb, $2::uuid)', [JSON.stringify(row), userId]);
  } catch (e) {
    console.error('feedback failed', (e as Error)?.message);
    return json({ success: false, error: 'feedback_unavailable' }, 503, PUBLIC_CORS);
  }
  return json({ success: true, stored: true }, 200, PUBLIC_CORS);
}

const DEFAULT_SUPPORT_EMAIL = 'sachinsap20@gmail.com';

// The three plans Fonix is sold as. Owner: change prices here, or override any field from the
// admin panel (payment_config.payload.plans[] matched by `code`). monthly/yearly prices are PLACEHOLDERS.
const DEFAULT_PLANS: Array<{ code: string; name: string; badge?: string; days: number; priceUsd: number; pricePkr: number; features: string[] }> = [
  { code: 'monthly', name: 'Fonix Monthly', days: 30, priceUsd: 9, pricePkr: 2500,
    features: ['Full Fonix AI on one Windows PC', 'Key runs for exactly 30 days from activation', 'Bring your own API keys', 'Updates while your key is active', 'Support by email'] },
  { code: 'yearly', name: 'Fonix Yearly', badge: 'Best value', days: 365, priceUsd: 49, pricePkr: 13500,
    features: ['Full Fonix AI on one Windows PC', 'Key runs for exactly 365 days from activation', 'Bring your own API keys', 'Updates while your key is active', 'Support by email'] },
  { code: 'lifetime', name: 'Fonix Lifetime', badge: 'Yours for life', days: 0, priceUsd: 59, pricePkr: 15700,
    features: ['Full Fonix AI on one Windows PC', 'Never expires', 'Bring your own API keys', 'All updates included', 'Priority support'] },
];

const num = (v: unknown): number | undefined => (typeof v === 'number' && Number.isFinite(v) && v >= 0 ? v : undefined);

/** Exactly monthly / yearly / lifetime: stored values override defaults; cloud and unknown codes are dropped. */
function buildPlans(stored: Obj): Obj[] {
  const list = Array.isArray(stored.plans) ? stored.plans.filter(isObj) : [];
  return DEFAULT_PLANS.map((d) => {
    const r = list.find((x) => x.code === d.code) ?? {};
    const features = Array.isArray(r.features) ? r.features.map((f) => str(f, 200)).filter((f): f is string => Boolean(f)).slice(0, 12) : [];
    const name = str(r.name, 60);
    return {
      code: d.code,
      // names from older configs still say Stonic or Cloud: fall back to the default
      name: name && !/stonic|cloud/i.test(name) ? name : d.name,
      badge: str(r.badge, 40) && !/stonic|cloud/i.test(String(r.badge)) ? str(r.badge, 40) : d.badge,
      days: d.days,
      months: d.days === 0 ? 0 : d.days === 30 ? 1 : 12,
      priceUsd: num(r.priceUsd) ?? d.priceUsd,
      pricePkr: num(r.pricePkr) ?? d.pricePkr,
      features: features.length ? features : d.features,
    };
  }).map((p) => prune(p));
}

interface Settings { exe_updates_enabled: boolean; dynamic_updates_enabled: boolean; message: string | null }

async function loadSettings(env: Env): Promise<Settings | null> {
  try {
    return await one<Settings>(env, 'select exe_updates_enabled, dynamic_updates_enabled, message from public.update_settings where id = 1');
  } catch {
    return null;
  }
}

async function publicConfig(env: Env): Promise<Response> {
  const [cfg, settings] = await Promise.all([
    one<{ payload: Obj }>(env, "select payload from public.payment_config where id = 'default'"),
    loadSettings(env),
  ]);
  const stored = isObj(cfg?.payload) ? cfg!.payload : {};
  // Legacy keys the app already reads stay (minus anything secret-looking); plan/payments/supportEmail are rebuilt from a whitelist.
  const config: Obj = { ...(scrub(stored) as Obj), ...publicShape(stored), plans: buildPlans(stored) };
  const supportEmail = typeof config.supportEmail === 'string' && config.supportEmail ? config.supportEmail : DEFAULT_SUPPORT_EMAIL;
  config.supportEmail = supportEmail;
  config.support_email = supportEmail;
  if (isObj(config.support)) config.support = { ...config.support, email: supportEmail };
  return json({ success: true, ok: true, config, ...config, updates: settings, serverTime: new Date().toISOString() }, 200, {
    ...PUBLIC_CORS, 'cache-control': 'public, max-age=60, s-maxage=60',
  });
}

/** Same decision the app makes locally in accessEnvelope(), available to the website / other clients. */
async function entitlement(req: Request, env: Env, url: URL): Promise<Response> {
  const s = (await getBearerSession(req, env)) ?? (await getSession(req, env, url));
  if (!s) return fail(401, 'not_signed_in', 'Sign in required.');
  const ent = await oneAs<{ plan: string | null; status: string | null; period_end: string | null }>(
    env, { userId: s.user.id }, 'select plan, status, period_end from public.entitlements where user_id = $1 limit 1', [s.user.id],
  );
  const plan = ent?.plan ?? null;
  const status = ent?.status ?? 'none';
  const periodEnd = ent?.period_end ?? null;
  const notExpired = !periodEnd || new Date(periodEnd).getTime() > Date.now();
  const approved = Boolean(ent) && notExpired && ['active', 'trialing', 'lifetime'].includes(status);
  // One device per key: when the app sends its deviceId, the plan only counts if a license is bound to THIS device.
  const deviceId = url.searchParams.get('deviceId');
  if (deviceId) {
    if (!/^[A-Za-z0-9][A-Za-z0-9._:-]{5,127}$/.test(deviceId)) return fail(400, 'bad_request', 'deviceId is not valid.');
    const lic = await licenseStatus(env, s.user.id, deviceId);
    if (!lic) return json({ success: true, ok: true, approved: false, plan, status, periodEnd, email: s.user.email || '', license: { error: 'license_unavailable' } });
    if (lic.available) {
      const licensed = lic.active && !lic.expired && lic.deviceMatch;
      return json({
        success: true, ok: true, approved: licensed, plan: licensed ? lic.plan ?? plan : plan, status: licensed ? status : lic.expired ? 'expired' : 'inactive', periodEnd: lic.expiresAt ?? periodEnd,
        email: s.user.email || '',
        license: {
          active: lic.active, deviceMatch: lic.deviceMatch, plan: lic.plan, keyHint: lic.keyHint,
          expiresAt: lic.expiresAt, daysLeft: lic.daysLeft, durationDays: lic.durationDays, expired: lic.expired,
        },
      });
    }
  }
  return json({ success: true, ok: true, approved, plan, status, periodEnd, email: s.user.email || '' });
}

// ------------------------------------------------------- signed-in desktop data
// Small authenticated endpoints the Electron main process uses instead of
// talking to the database directly. Cookie sessions need a same-site Origin
// for writes; Bearer device tokens cannot be CSRF'd.

async function authenticated(req: Request, env: Env, url: URL) {
  const bearer = await getBearerSession(req, env);
  if (bearer) return { s: bearer, viaCookie: false };
  const cookie = await getSession(req, env, url);
  return cookie ? { s: cookie, viaCookie: true } : null;
}

async function meData(req: Request, env: Env, url: URL): Promise<Response | null> {
  const p = url.pathname;
  if (p === '/api/me/profile' && (req.method === 'GET' || req.method === 'PATCH')) {
    const a = await authenticated(req, env, url);
    if (!a) return fail(401, 'not_signed_in', 'Sign in required.');
    if (req.method === 'PATCH' && a.viaCookie && !isSameSiteRequest(req, url)) return fail(403, 'bad_origin', 'Cross-site request blocked.');
    if (req.method === 'GET') {
      const row = await oneAs(env, { userId: a.s.user.id }, 'select id, email, display_name, avatar_url, data, created_at, last_sign_in_at from public.profiles where id = $1', [a.s.user.id]);
      return json({ ok: true, profile: row });
    }
    const b = await readJson<Obj>(req, 64 * 1024);
    if (!b) return fail(400, 'bad_request', 'Invalid body.');
    const row = await oneAs(
      env,
      { userId: a.s.user.id },
      `update public.profiles set
         display_name = coalesce($2, display_name),
         avatar_url   = coalesce($3, avatar_url),
         data         = coalesce($4::jsonb, data)
       where id = $1 returning id, email, display_name, avatar_url, data`,
      [a.s.user.id,
        typeof b.display_name === 'string' ? b.display_name.slice(0, 200) : null,
        typeof b.avatar_url === 'string' && /^https:\/\//.test(b.avatar_url) ? b.avatar_url.slice(0, 500) : null,
        isObj(b.data) ? JSON.stringify(b.data) : null],
    );
    return json({ ok: true, profile: row });
  }

  if (p === '/api/me/app-data' && req.method === 'POST') {
    const a = await authenticated(req, env, url);
    if (!a) return fail(401, 'not_signed_in', 'Sign in required.');
    if (a.viaCookie && !isSameSiteRequest(req, url)) return fail(403, 'bad_origin', 'Cross-site request blocked.');
    const b = await readJson<Obj>(req, 256 * 1024);
    if (!b) return fail(400, 'bad_request', 'Invalid body.');
    const kind = typeof b.kind === 'string' ? b.kind.slice(0, 40) : '';
    const id = typeof b.id === 'string' ? b.id.slice(0, 80) : '';
    if (!kind || !id) return fail(400, 'bad_request', 'kind and id are required.');
    await sqlAs(
      env,
      { userId: a.s.user.id },
      `insert into public.app_data (user_id, kind, id, payload, updated_at) values ($1, $2, $3, $4::jsonb, now())
       on conflict (user_id, kind, id) do update set payload = excluded.payload, updated_at = now()`,
      [a.s.user.id, kind, id, JSON.stringify(b.payload ?? null)],
    );
    return json({ ok: true });
  }

  if (p === '/api/me/character' && req.method === 'POST') {
    const a = await authenticated(req, env, url);
    if (!a) return fail(401, 'not_signed_in', 'Sign in required.');
    if (a.viaCookie && !isSameSiteRequest(req, url)) return fail(403, 'bad_origin', 'Cross-site request blocked.');
    const b = await readJson<Obj>(req, 4096);
    const character = typeof b?.character === 'string' && /^(female|male)_[a-z_]{1,30}$/.test(b.character) ? b.character : '';
    if (!character) return fail(400, 'bad_request', 'character is required.');
    await sqlAs(
      env,
      { userId: a.s.user.id },
      `insert into public.user_characters (user_id, email, character, picked, updated_at) values ($1, $2, $3, $4, now())
       on conflict (user_id) do update set email = excluded.email, character = excluded.character, picked = excluded.picked, updated_at = now()`,
      [a.s.user.id, a.s.user.email, character, b?.picked === true],
    );
    return json({ ok: true });
  }

  if (p === '/api/me/onboarding' && req.method === 'POST') {
    const a = await authenticated(req, env, url);
    if (!a) return fail(401, 'not_signed_in', 'Sign in required.');
    if (a.viaCookie && !isSameSiteRequest(req, url)) return fail(403, 'bad_origin', 'Cross-site request blocked.');
    const b = await readJson<Obj>(req, 64 * 1024);
    if (!b) return fail(400, 'bad_request', 'Invalid body.');
    await sqlAs(
      env,
      { userId: a.s.user.id },
      `insert into public.onboarding (user_id, step, progress, completed, updated_at) values ($1, $2, $3::jsonb, $4, now())
       on conflict (user_id) do update set step = excluded.step, progress = excluded.progress, completed = excluded.completed, updated_at = now()`,
      [a.s.user.id, typeof b.step === 'string' ? b.step.slice(0, 40) : null, JSON.stringify(b.progress ?? null), b.completed === true],
    );
    return json({ ok: true });
  }

  if (p === '/api/leads' && req.method === 'POST') {
    if (await rateLimit(env, `leads:${clientIp(req)}`, 20, 60_000)) return fail(429, 'rate_limited');
    const a = await authenticated(req, env, url);
    if (a?.viaCookie && !isSameSiteRequest(req, url)) return fail(403, 'bad_origin', 'Cross-site request blocked.');
    const b = await readJson<Obj>(req, 16 * 1024);
    if (!b) return fail(400, 'bad_request', 'Invalid body.');
    await sqlAs(
      env,
      { userId: a?.s.user.id ?? null },
      'insert into public.leads (user_id, email, source, payload) values ($1, $2, $3, $4::jsonb)',
      [a?.s.user.id ?? null,
        typeof b.email === 'string' ? b.email.slice(0, 320) : null,
        typeof b.source === 'string' ? b.source.slice(0, 40) : null,
        JSON.stringify(isObj(b.payload) ? b.payload : {})],
    );
    return json({ ok: true });
  }
  return null;
}


export async function handleApp(req: Request, env: Env, url: URL): Promise<Response | null> {
  const p = url.pathname;
  if (p === '/api/health') return json({ ok: true, service: 'fonix-web', time: new Date().toISOString() }, 200, PUBLIC_CORS);
  if (p === '/api/time') return json({ ok: true, now: Date.now(), iso: new Date().toISOString() }, 200, PUBLIC_CORS);
  if (p === '/api/config/public' && req.method === 'GET') return publicConfig(env);
  if (p === '/api/me/entitlement' && req.method === 'GET') return entitlement(req, env, url);
  const me = await meData(req, env, url);
  if (me) return me;

  if (req.method !== 'POST') return null;
  if (p === '/api/telemetry/app-open') return ingest(req, env, 'events', 'fonix_ingest_app_events', cleanOpen);
  if (p === '/api/telemetry/runs') return ingest(req, env, 'runs', 'fonix_ingest_run_events', cleanRun);
  if (p === '/api/telemetry/onboarding') return ingest(req, env, 'steps', 'fonix_ingest_onboarding', cleanStep);
  if (p === '/api/feedback') return feedback(req, env);
  return null;
}
