// /api/auth/*  - sign-in through Neon Auth (Managed Better Auth), with the
// session kept in first-party cookies relayed by this Worker.
//
//   POST /api/auth/logout
//   GET  /api/auth/session
//   GET  /api/auth/google?next=/account
//   GET  /api/auth/callback          (Neon Auth redirects here after Google)
//   GET  /api/me                    session + plan (entitlement)
//   GET  /api/auth/remote-token      short-lived sealed token for the /app phone remote
//   GET  /api/auth/app/start?challenge=&state=   desktop app: begin Google sign-in
//   GET  /api/auth/app/callback                  redirects to /app-signin#ticket=...
//   POST /api/auth/app/exchange {ticket, verifier}  -> device session for the app
//   POST /api/auth/app/refresh  {refresh_token}     -> same session again
//   POST /api/auth/app/logout   (Bearer)            -> revoke the device session
//   ANY  /api/auth/{login,signup,forgot,reset}  -> 410 Gone
//   ANY  /api/auth/<anything else>  -> proxied to Neon Auth (get-session, sign-out, ...)

import {
  clearCookie, fail, isSameSiteRequest, isSecure, json, parseCookies, readJson,
  safeNextPath, serializeCookie, type Env,
} from '../lib/http';
import { exchangeOAuthSession, proxyAuth } from '../lib/auth';
import { open, safeEqual, seal, sha256b64url, TicketKeyMissing } from '../lib/ticket';
import {
  createDeviceToken, getBearerSession, getSession, publicUser, revokeDeviceToken, rotateDeviceToken, syncProfile,
} from '../lib/session';
import { logAuthEvent, one, oneAs, rateLimit } from '../lib/neon';

const NEXT_COOKIE = 'fnx_next';
const FLOW_COOKIE = 'fnx_flow';
const REMOVED_ROUTES = new Set(['/api/auth/login', '/api/auth/signup', '/api/auth/forgot', '/api/auth/reset']);

function withCookies(res: Response, cookies: string[]): Response {
  for (const c of cookies) res.headers.append('set-cookie', c);
  return res;
}

/** Turn a proxied {url} answer into the redirect the browser should follow. */
async function redirectToProvider(upstream: Response): Promise<Response> {
  const data = (await upstream.json().catch(() => null)) as { url?: string } | null;
  if (!upstream.ok || !data?.url) return fail(502, 'auth_unavailable', 'Sign-in service is unavailable right now.');
  const res = new Response(null, { status: 302, headers: { location: data.url, 'cache-control': 'no-store' } });
  const headers = upstream.headers as Headers & { getSetCookie?: () => string[] };
  for (const c of typeof headers.getSetCookie === 'function' ? headers.getSetCookie() : []) res.headers.append('set-cookie', c);
  return res;
}

function socialRequest(url: URL, callbackURL: string): Request {
  return new Request(`${url.origin}/api/auth/sign-in/social`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ provider: 'google', callbackURL }),
  });
}

function appSession(token: string, user: unknown) {
  // 30 days is the client's refresh cadence; the token itself is valid for a
  // year server-side and is rotated on every refresh.
  return { access_token: token, refresh_token: token, expires_in: 60 * 60 * 24 * 30, user };
}

/** The user shape the desktop app already reads (Supabase-compatible field names). */
function appUser(user: { id: string; email: string; name?: string | null; image?: string | null }) {
  return {
    id: user.id,
    email: user.email,
    user_metadata: { full_name: user.name || null, avatar_url: user.image || null },
    app_metadata: { provider: 'neon-auth' },
  };
}

/** Errors of the app hand-back flow are shown by /app-signin (fixed friendly texts). */
function appPage(code: string): Response {
  return new Response(null, {
    status: 302,
    headers: { location: `/app-signin#error=${code}`, 'cache-control': 'no-store', 'referrer-policy': 'no-referrer' },
  });
}

export async function handleAuth(req: Request, env: Env, url: URL): Promise<Response | null> {
  const path = url.pathname;
  const ip = req.headers.get('cf-connecting-ip') || 'unknown';

  if (REMOVED_ROUTES.has(path)) {
    return fail(410, 'gone', 'Email and password sign-in has been removed. Continue with Google at /login.');
  }

  if (path === '/api/auth/session' && req.method === 'GET') {
    const s = await getSession(req, env, url);
    if (!s) return json({ ok: true, signedIn: false });
    return withCookies(json({ ok: true, signedIn: true, user: publicUser(env, s.user) }), s.setCookies);
  }

  if (path === '/api/me' && req.method === 'GET') {
    const s = await getSession(req, env, url);
    if (!s) return fail(401, 'not_signed_in', 'Sign in required.');
    await syncProfile(env, s.user);
    const ent = await oneAs<{ plan: string | null; status: string | null; period_end: string | null; updated_at: string }>(
      env,
      { userId: s.user.id },
      'select plan, status, period_end, updated_at from public.entitlements where user_id = $1 limit 1',
      [s.user.id],
    );
    return withCookies(json({ ok: true, user: publicUser(env, s.user), entitlement: ent }), s.setCookies);
  }

  if (path === '/api/auth/remote-token' && req.method === 'GET') {
    const site = req.headers.get('sec-fetch-site');
    if (site && site !== 'same-origin') return fail(403, 'bad_origin', 'Cross-site request blocked.');
    const s = await getSession(req, env, url);
    if (!s) return fail(401, 'not_signed_in', 'Sign in required.');
    let token: string;
    try {
      token = await seal(env, 'remote', { uid: s.user.id, email: s.user.email, exp: Date.now() + 50 * 60_000 });
    } catch (e) {
      if (e instanceof TicketKeyMissing) return fail(503, 'not_configured', 'Remote control is not configured on the server yet.');
      throw e;
    }
    return withCookies(json({ ok: true, access_token: token, expires_at: Date.now() + 50 * 60_000, user_id: s.user.id }), s.setCookies);
  }

  if (path === '/api/auth/google' && req.method === 'GET') {
    if (await rateLimit(env, `google:${ip}`, 30, 60_000)) return fail(429, 'rate_limited', 'Too many attempts. Wait a minute.');
    const next = safeNextPath(url.searchParams.get('next'));
    const res = await redirectToProvider(await proxyAuth(socialRequest(url, `${url.origin}/api/auth/callback`), env, url, 'sign-in/social'));
    res.headers.append('set-cookie', serializeCookie(NEXT_COOKIE, next, { maxAge: 600, secure: isSecure(url), path: '/api/auth' }));
    return res;
  }

  if (path === '/api/auth/callback' && req.method === 'GET') {
    const next = safeNextPath(parseCookies(req)[NEXT_COOKIE]);
    const { user, cookies, status } = await exchangeOAuthSession(req, env, url);
    if (!user) {
      // Identifiers only: never tokens, cookies or the referer.
      await logAuthEvent(env, {
        event: 'sign_in_failed', ip, userAgent: req.headers.get('user-agent'),
        detail: {
          status,
          hasVerifier: url.searchParams.has('neon_auth_session_verifier'),
          hasCode: url.searchParams.has('code'),
        },
      });
    } else {
      await logAuthEvent(env, { event: 'sign_in_success', userId: user.id, email: user.email, ip, userAgent: req.headers.get('user-agent') });
    }
    const res = new Response(null, {
      status: 302,
      headers: { location: user ? next : '/login?error=exchange_failed', 'cache-control': 'no-store' },
    });
    for (const c of cookies) res.headers.append('set-cookie', c);
    res.headers.append('set-cookie', clearCookie(NEXT_COOKIE, isSecure(url), '/api/auth'));
    return res;
  }

  // ------------------------------------------------ desktop app sign-in
  // The app opens /api/auth/app/start?challenge=<S256 of its verifier>&state=..
  // We run the Google flow server-side, then hand back a one-time ticket that
  // the app trades for a long-lived device token.
  if (path === '/api/auth/app/start' && req.method === 'GET') {
    if (await rateLimit(env, `appstart:${ip}`, 20, 60_000)) return appPage('rate_limited');
    const challenge = url.searchParams.get('challenge') || '';
    const state = url.searchParams.get('state') || '';
    if (!/^[A-Za-z0-9_-]{43}$/.test(challenge) || !/^[A-Za-z0-9_-]{16,128}$/.test(state)) return appPage('invalid_link');
    let flow: string;
    try {
      flow = await seal(env, 'flow', { c: challenge, s: state, exp: Date.now() + 10 * 60_000 });
    } catch (e) {
      if (e instanceof TicketKeyMissing) return appPage('not_configured');
      throw e;
    }
    const res = await redirectToProvider(
      await proxyAuth(socialRequest(url, `${url.origin}/api/auth/app/callback`), env, url, 'sign-in/social'),
    );
    res.headers.append('set-cookie', serializeCookie(FLOW_COOKIE, flow, { maxAge: 600, secure: isSecure(url), path: '/api/auth/app' }));
    return res;
  }

  if (path === '/api/auth/app/callback' && req.method === 'GET') {
    const secure = isSecure(url);
    const done = (fragment: string) => {
      const r = new Response(null, {
        status: 302,
        headers: { location: `/app-signin#${fragment}`, 'cache-control': 'no-store', 'referrer-policy': 'no-referrer' },
      });
      r.headers.append('set-cookie', clearCookie(FLOW_COOKIE, secure, '/api/auth/app'));
      return r;
    };
    if (await rateLimit(env, `appcb:${ip}`, 30, 60_000)) return done('error=rate_limited');
    let flow: Record<string, any> | null;
    try {
      flow = await open(env, 'flow', parseCookies(req)[FLOW_COOKIE] || '');
    } catch (e) {
      if (e instanceof TicketKeyMissing) return done('error=not_configured');
      throw e;
    }
    if (!flow) return done('error=expired');
    const { user, cookies } = await exchangeOAuthSession(req, env, url);
    if (!user) return done('error=failed');
    await syncProfile(env, user);
    const deviceName = req.headers.get('user-agent')?.slice(0, 200) || null;
    const deviceToken = await createDeviceToken(env, user.id, deviceName);
    await logAuthEvent(env, {
      event: 'device_registered', userId: user.id, email: user.email, ip, userAgent: deviceName,
      detail: { flow: 'app-signin' },
    });
    const ticket = await seal(env, 'ticket', { dt: deviceToken, c: flow.c, u: appUser(user), exp: Date.now() + 60_000 });
    const r = done(`ticket=${ticket}&state=${encodeURIComponent(flow.s)}`);
    for (const c of cookies) r.headers.append('set-cookie', c);
    return r;
  }

  if (path === '/api/auth/app/exchange' && req.method === 'POST') {
    if (await rateLimit(env, `appex:${ip}`, 20, 60_000)) return fail(429, 'rate_limited', 'Too many attempts. Wait a minute.');
    const body = await readJson<Record<string, unknown>>(req);
    const ticketStr = typeof body?.ticket === 'string' ? body.ticket : '';
    const verifier = typeof body?.verifier === 'string' ? body.verifier : '';
    if (!ticketStr || !/^[A-Za-z0-9_-]{32,256}$/.test(verifier)) return fail(400, 'bad_request', 'Invalid request.');
    let t: Record<string, any> | null;
    try {
      t = await open(env, 'ticket', ticketStr);
    } catch (e) {
      if (e instanceof TicketKeyMissing) return fail(503, 'not_configured', 'App sign-in is not configured on the server yet.');
      throw e;
    }
    if (!t || typeof t.dt !== 'string' || typeof t.c !== 'string') {
      return fail(401, 'bad_ticket', 'This sign-in expired. Start again from the Fonix app.');
    }
    if (!safeEqual(await sha256b64url(verifier), t.c)) {
      return fail(401, 'bad_verifier', 'This sign-in does not belong to this app session.');
    }
    await logAuthEvent(env, {
      event: 'device_token_issued', userId: (t.u && typeof t.u.id === 'string') ? t.u.id : null,
      ip, userAgent: req.headers.get('user-agent'),
    });
    return json({ ok: true, session: appSession(t.dt, t.u ?? null) });
  }

  if (path === '/api/auth/app/refresh' && req.method === 'POST') {
    if (await rateLimit(env, `appref:${ip}`, 60, 60_000)) return fail(429, 'rate_limited', 'Too many attempts. Wait a minute.');
    const body = await readJson<Record<string, unknown>>(req);
    const rt = typeof body?.refresh_token === 'string' ? body.refresh_token : '';
    if (!/^[A-Za-z0-9._-]{6,4096}$/.test(rt)) return fail(400, 'bad_request', 'Invalid request.');
    const probe = new Request(url.origin, { headers: { authorization: `Bearer ${rt}` } });
    const s = await getBearerSession(probe, env);
    if (!s) return fail(401, 'invalid_refresh', 'Session expired. Sign in again.');
    // Rotation: the presented token stops working for refresh immediately and
    // is replaced by a fresh one (the old one keeps a 5 minute grace for calls
    // already in flight). A replayed token cannot mint another session.
    const next = await rotateDeviceToken(env, rt, null);
    if (!next) {
      await logAuthEvent(env, { event: 'device_refresh_failed', userId: s.user.id, ip });
      return fail(401, 'invalid_refresh', 'Session expired. Sign in again.');
    }
    await logAuthEvent(env, { event: 'device_token_rotated', userId: s.user.id, ip });
    return json({ ok: true, session: appSession(next, appUser(s.user)) });
  }

  if (path === '/api/auth/app/logout' && req.method === 'POST') {
    const m = /^Bearer\s+([A-Za-z0-9._-]{20,4096})$/.exec(req.headers.get('authorization') || '');
    if (m) {
      await revokeDeviceToken(env, m[1]);
      await logAuthEvent(env, { event: 'device_revoked', ip });
    }
    return json({ ok: true });
  }

  if (path === '/api/auth/logout' && req.method === 'POST') {
    if (!isSameSiteRequest(req, url)) return fail(403, 'bad_origin', 'Cross-site request blocked.');
    const upstream = await proxyAuth(req, env, url, 'sign-out');
    const res = json({ ok: true });
    const headers = upstream.headers as Headers & { getSetCookie?: () => string[] };
    for (const c of typeof headers.getSetCookie === 'function' ? headers.getSetCookie() : []) res.headers.append('set-cookie', c);
    res.headers.append('set-cookie', clearCookie(NEXT_COOKIE, isSecure(url), '/api/auth'));
    return res;
  }

  // Everything else under /api/auth/ is Neon Auth's own API (get-session,
  // sign-out, sign-in/email, ...): proxy it and relay the cookies.
  if (path.startsWith('/api/auth/')) {
    const rest = path.slice('/api/auth/'.length);
    if (!rest) return null;
    return proxyAuth(req, env, url, rest);
  }
  return null;
}
