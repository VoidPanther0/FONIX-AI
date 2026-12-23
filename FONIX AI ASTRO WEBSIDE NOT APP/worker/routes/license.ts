// /api/license/*  - one license key, one device, fully server-side.
//   POST /api/license/activate   { key, deviceId, deviceName }
//   GET  /api/license/status?deviceId=...
//   GET  /api/license/request
//   POST /api/license/request    { deviceId, note }
// Auth: Authorization: Bearer <device token> (desktop app) or the site cookie
// session (cookie POSTs also need a same-site Origin). All licence logic runs
// in Postgres functions (see neon/migrations/0001_fonix_schema.sql); the key is
// never logged, stored in plaintext or echoed back.

import { clientIp, fail, isSameSiteRequest, json, readJson, type Env } from '../lib/http';
import { getBearerSession, getSession, type Session } from '../lib/session';
import { oneAs, rateLimit } from '../lib/neon';

type Obj = Record<string, unknown>;
const isObj = (v: unknown): v is Obj => Boolean(v) && typeof v === 'object' && !Array.isArray(v);

const KEY_RE = /^[A-Za-z0-9][A-Za-z0-9-]{7,63}$/;
const DEVICE_RE = /^[A-Za-z0-9][A-Za-z0-9._:-]{5,127}$/;

export const LICENSE_MESSAGES: Record<string, string> = {
  ok: 'License activated on this device.',
  invalid_key: 'That license key is not valid. Check it and try again.',
  key_in_use: 'This key is already activated on another device. Ask support to reset it.',
  device_mismatch: 'This license is linked to a different device.',
  expired: 'This license has expired. Ask support to renew it.',
  revoked: 'This license has been revoked. Contact support.',
  too_many_attempts: 'Too many attempts. Please wait a few minutes and try again.',
};
const HTTP_FOR_CODE: Record<string, number> = { invalid_key: 404, key_in_use: 409, device_mismatch: 409, expired: 403, revoked: 403, too_many_attempts: 429 };

/**
 * Call one of the licence SQL functions. `status: 404` keeps the old
 * "not deployed yet" meaning when the function is missing.
 */
async function licenseFn(env: Env, userId: string, fn: string, args: unknown[]): Promise<{ ok: boolean; o: Obj | null; status: number }> {
  const params = args.map((_, i) => `$${i + 1}`).join(', ');
  try {
    const row = await oneAs<{ o: unknown }>(env, { userId }, `select public.${fn}(${params}) as o`, args);
    return { ok: true, o: isObj(row?.o) ? row!.o as Obj : null, status: 200 };
  } catch (e) {
    const code = String((e as { code?: string })?.code || '');
    if (code === '42883') return { ok: false, o: null, status: 404 };
    console.error('license fn failed', fn, (e as Error)?.message);
    return { ok: false, o: null, status: 502 };
  }
}

export interface LicenseState {
  available: boolean;
  active: boolean;
  plan: string | null;
  deviceMatch: boolean;
  keyHint: string | null;
  keyValue: string | null;
  deviceName: string | null;
  expiresAt: string | null;
  daysLeft: number | null;
  durationDays: number | null;
  expired: boolean;
}

export interface LicenseRequestState {
  available: boolean;
  canRequest: boolean;
  lastRequestAt: string | null;
  nextRequestAt: string | null;
  cooldownDays: number;
  durationDays: number;
  hasActiveLicense: boolean;
  licenseExpiresAt: string | null;
}

/** The account dashboard only offers 3-day keys and one request per 3 days. */
export const LICENSE_REQUEST_DAYS = 3;

export const REQUEST_MESSAGES: Record<string, string> = {
  ok: 'Your 3-day license request has been recorded.',
  cooldown: 'You already sent a request. You can send a new request after 3 days.',
  active_license: 'Your license is still active. You can request a new key after it expires.',
  bad_device: 'Paste your Device ID from Fonix → Settings → Subscription → Copy device ID.',
  not_signed_in: 'Sign in required.',
};

async function licenseRequestStatus(env: Env, userId: string): Promise<LicenseRequestState | null> {
  const r = await licenseFn(env, userId, 'fonix_request_status', [userId]);
  if (r.status === 404) {
    return {
      available: false, canRequest: false, lastRequestAt: null, nextRequestAt: null,
      cooldownDays: LICENSE_REQUEST_DAYS, durationDays: LICENSE_REQUEST_DAYS, hasActiveLicense: false, licenseExpiresAt: null,
    };
  }
  if (!r.ok || !r.o) return null;
  const o = r.o;
  return {
    available: true,
    canRequest: o.can_request === true,
    lastRequestAt: typeof o.last_request_at === 'string' ? o.last_request_at : null,
    nextRequestAt: typeof o.next_request_at === 'string' ? o.next_request_at : null,
    cooldownDays: typeof o.cooldown_days === 'number' ? o.cooldown_days : LICENSE_REQUEST_DAYS,
    durationDays: typeof o.duration_days === 'number' ? o.duration_days : LICENSE_REQUEST_DAYS,
    hasActiveLicense: o.has_active_license === true,
    licenseExpiresAt: typeof o.license_expires_at === 'string' ? o.license_expires_at : null,
  };
}

export async function licenseStatus(env: Env, userId: string, deviceId: string): Promise<LicenseState | null> {
  const r = await licenseFn(env, userId, 'fonix_license_status', [userId, deviceId]);
  if (r.status === 404) {
    return { available: false, active: false, plan: null, deviceMatch: false, keyHint: null, keyValue: null, deviceName: null, expiresAt: null, daysLeft: null, durationDays: null, expired: false };
  }
  if (!r.ok) return null;
  const o = r.o ?? {};
  return {
    available: true,
    active: o.active === true,
    plan: typeof o.plan === 'string' ? o.plan : null,
    deviceMatch: o.device_match === true,
    keyHint: typeof o.key_hint === 'string' ? o.key_hint : null,
    keyValue: typeof o.key_value === 'string' ? o.key_value : null,
    deviceName: typeof o.device_name === 'string' ? o.device_name : null,
    expiresAt: typeof o.expires_at === 'string' ? o.expires_at : null,
    daysLeft: typeof o.days_left === 'number' ? o.days_left : null,
    durationDays: typeof o.duration_days === 'number' ? o.duration_days : null,
    expired: o.expired === true,
  };
}

async function authenticate(req: Request, env: Env, url: URL): Promise<{ s: Session; viaCookie: boolean } | null> {
  const b = await getBearerSession(req, env);
  if (b) return { s: b, viaCookie: false };
  const c = await getSession(req, env, url);
  return c ? { s: c, viaCookie: true } : null;
}

const done = (res: Response, s: Session) => {
  for (const c of s.setCookies) res.headers.append('set-cookie', c);
  res.headers.set('cache-control', 'no-store');
  return res;
};

export async function handleLicense(req: Request, env: Env, url: URL): Promise<Response | null> {
  const p = url.pathname;
  if (p !== '/api/license/activate' && p !== '/api/license/status' && p !== '/api/license/request') return null;
  const a = await authenticate(req, env, url);
  if (!a) return fail(401, 'not_signed_in', 'Sign in required.');
  const { s } = a;

  if (p === '/api/license/request') {
    if (req.method === 'GET') {
      const st = await licenseRequestStatus(env, s.user.id);
      if (!st) return done(fail(502, 'license_unavailable', 'Could not check your request status right now.'), s);
      if (!st.available) return done(fail(503, 'license_unavailable', 'License requests are not set up yet.'), s);
      return done(json({
        ok: true,
        canRequest: st.canRequest,
        lastRequestAt: st.lastRequestAt,
        nextRequestAt: st.nextRequestAt,
        cooldownDays: st.cooldownDays,
        durationDays: st.durationDays,
        hasActiveLicense: st.hasActiveLicense,
        licenseExpiresAt: st.licenseExpiresAt,
      }), s);
    }
    if (req.method !== 'POST') return done(fail(405, 'method_not_allowed'), s);
    if (a.viaCookie && !isSameSiteRequest(req, url)) return done(fail(403, 'bad_origin', 'Cross-site request blocked.'), s);
    if (await rateLimit(env, `licreq:${s.user.id}`, 6, 10 * 60_000) || await rateLimit(env, `licreq-ip:${clientIp(req)}`, 20, 10 * 60_000)) {
      return done(json({ ok: false, code: 'too_many_attempts', message: 'Too many attempts. Please wait a few minutes and try again.' }, 429), s);
    }
    const b = await readJson<Obj>(req, 8 * 1024);
    const deviceId = typeof b?.deviceId === 'string' ? b.deviceId.trim() : '';
    // eslint-disable-next-line no-control-regex
    const note = (typeof b?.note === 'string' ? b.note.replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/g, '').trim() : '').slice(0, 600);
    if (!DEVICE_RE.test(deviceId)) return done(json({ ok: false, code: 'bad_device', message: REQUEST_MESSAGES.bad_device }, 400), s);

    const r = await licenseFn(env, s.user.id, 'fonix_request_license', [s.user.id, deviceId, note || null]);
    if (r.status === 404) return done(fail(503, 'license_unavailable', 'License requests are not set up yet.'), s);
    const o = r.o;
    if (!r.ok || !o) return done(fail(502, 'license_unavailable', 'Could not save your request right now. Try again shortly.'), s);
    const code = typeof o.code === 'string' ? o.code : o.ok === true ? 'ok' : 'unknown';
    if (o.ok === true) {
      return done(json({
        ok: true, code: 'ok', message: REQUEST_MESSAGES.ok,
        durationDays: typeof o.duration_days === 'number' ? o.duration_days : LICENSE_REQUEST_DAYS,
        nextRequestAt: typeof o.next_request_at === 'string' ? o.next_request_at : null,
      }), s);
    }
    if (code === 'cooldown') {
      return done(json({
        ok: false, code, message: REQUEST_MESSAGES.cooldown,
        nextRequestAt: typeof o.next_request_at === 'string' ? o.next_request_at : null,
      }, 429), s);
    }
    if (code === 'active_license') {
      return done(json({
        ok: false, code, message: REQUEST_MESSAGES.active_license,
        expiresAt: typeof o.expires_at === 'string' ? o.expires_at : null,
      }, 409), s);
    }
    if (code === 'not_signed_in') return done(fail(401, 'not_signed_in', REQUEST_MESSAGES.not_signed_in), s);
    if (code === 'bad_device') return done(json({ ok: false, code, message: REQUEST_MESSAGES.bad_device }, 400), s);
    return done(json({ ok: false, code, message: REQUEST_MESSAGES[code] || 'This request could not be saved.' }, 400), s);
  }

  if (p === '/api/license/status') {
    if (req.method !== 'GET') return done(fail(405, 'method_not_allowed'), s);
    const deviceId = url.searchParams.get('deviceId') || 'web-account';
    if (!DEVICE_RE.test(deviceId)) return done(fail(400, 'bad_request', 'deviceId is missing or not valid.'), s);
    const st = await licenseStatus(env, s.user.id, deviceId);
    if (!st) return done(fail(502, 'license_unavailable', 'Could not check your license right now.'), s);
    if (!st.available) return done(fail(503, 'license_unavailable', 'Licensing is not set up yet.'), s);
    return done(json({
      ok: true, active: st.active, plan: st.plan, deviceMatch: st.deviceMatch, keyHint: st.keyHint, licenseKey: st.keyValue, deviceName: st.deviceName,
      expiresAt: st.expiresAt, daysLeft: st.daysLeft, durationDays: st.durationDays, expired: st.expired,
      lifetime: st.active && !st.expired && (st.plan === 'lifetime' || !st.expiresAt),
      bound: Boolean(st.keyHint) && st.deviceMatch,
    }), s);
  }

  if (req.method !== 'POST') return done(fail(405, 'method_not_allowed'), s);
  if (a.viaCookie && !isSameSiteRequest(req, url)) return done(fail(403, 'bad_origin', 'Cross-site request blocked.'), s);
  if (await rateLimit(env, `lic:${s.user.id}`, 10, 10 * 60_000) || await rateLimit(env, `lic-ip:${clientIp(req)}`, 30, 10 * 60_000)) {
    return done(json({ ok: false, code: 'too_many_attempts', message: LICENSE_MESSAGES.too_many_attempts }, 429), s);
  }
  const b = await readJson<Obj>(req, 4 * 1024);
  const key = typeof b?.key === 'string' ? b.key.trim() : '';
  const deviceId = typeof b?.deviceId === 'string' ? b.deviceId.trim() : '';
  // eslint-disable-next-line no-control-regex
  const deviceName = (typeof b?.deviceName === 'string' ? b.deviceName.replace(/[\u0000-\u001f\u007f]/g, '').trim() : '').slice(0, 80);
  if (!KEY_RE.test(key)) return done(json({ ok: false, code: 'invalid_key', message: LICENSE_MESSAGES.invalid_key }, 400), s);
  if (!DEVICE_RE.test(deviceId)) return done(fail(400, 'bad_request', 'deviceId is missing or not valid.'), s);

  const r = await licenseFn(env, s.user.id, 'fonix_activate_license', [s.user.id, key, deviceId, deviceName || null]);
  if (r.status === 404) return done(fail(503, 'license_unavailable', 'Licensing is not set up yet.'), s);
  const o = r.o;
  if (!r.ok || !o) return done(fail(502, 'license_unavailable', 'Could not activate right now. Try again shortly.'), s);
  const code = typeof o.code === 'string' ? o.code : o.ok === true ? 'ok' : 'invalid_key';
  if (o.ok === true) {
    return done(json({ ok: true, code: 'ok', plan: typeof o.plan === 'string' ? o.plan : null, message: LICENSE_MESSAGES.ok }), s);
  }
  return done(json({ ok: false, code, message: LICENSE_MESSAGES[code] || 'This key could not be activated.' }, HTTP_FOR_CODE[code] ?? 400), s);
}
