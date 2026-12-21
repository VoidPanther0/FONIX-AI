// Neon Auth (Managed Better Auth) access for the website Worker.
//
// The browser only ever talks to this Worker's own origin. Every /api/auth/*
// request is forwarded to the Neon Auth server and its Set-Cookie headers are
// relayed back with the Domain attribute stripped, so the session cookie lives
// on the Worker's domain (the same first-party model the Supabase setup used).
//
// OAuth finishes on the Auth server, which redirects back here with a
// `neon_auth_session_verifier` parameter. Forwarding that request to
// `get-session` (with the challenge cookie) exchanges it for the session
// cookie - the flow Neon's own SDK implements (see @neon/auth/server).

import type { Env } from './http';

export interface AuthUser {
  id: string;
  email: string;
  name?: string | null;
  image?: string | null;
  emailVerified?: boolean;
}

export interface AuthSession {
  user: AuthUser;
  session?: Record<string, unknown>;
}

export function authBase(env: Env): string {
  const base = (env.NEON_AUTH_BASE_URL || '').replace(/\/+$/, '');
  if (!base) throw new Error('NEON_AUTH_BASE_URL is not configured');
  return base;
}

/** The cookies that belong to Neon Auth (everything except our own fnx_* ones). */
export function neonAuthCookies(header: string | null): string {
  if (!header) return '';
  return header
    .split(';')
    .map((s) => s.trim())
    .filter(Boolean)
    .filter((c) => !c.startsWith('fnx_'))
    .join('; ');
}

// ------------------------------------------------------------------ cookies

/** Keep only the cookie itself and its safe attributes; the Worker owns the domain. */
function rewriteSetCookie(cookie: string): string {
  const parts = cookie.split(';');
  const kept = [parts[0].trim()];
  for (const part of parts.slice(1)) {
    const p = part.trim();
    if (!p || /^domain=/i.test(p) || /^samesite=/i.test(p) || /^partitioned$/i.test(p)) continue;
    kept.push(p);
  }
  kept.push('SameSite=Lax');
  return kept.join('; ');
}

export function relayCookies(res: Response): string[] {
  const headers = res.headers as Headers & { getSetCookie?: () => string[] };
  if (typeof headers.getSetCookie === 'function') return headers.getSetCookie().map(rewriteSetCookie);
  const single = res.headers.get('set-cookie');
  return single ? [rewriteSetCookie(single)] : [];
}

// ------------------------------------------------------------------ proxying

const FORWARDED_REQUEST_HEADERS = ['content-type', 'accept', 'origin', 'referer', 'user-agent'];

/**
 * Forward one browser request to the Neon Auth server and relay the answer
 * (status, location, set-cookie). `path` is relative to the Auth base URL.
 */
export async function proxyAuth(req: Request, env: Env, url: URL, path: string): Promise<Response> {
  const upstream = new URL(`${authBase(env)}/${path.replace(/^\/+/, '')}`);
  upstream.search = url.search;
  const headers = new Headers();
  for (const name of FORWARDED_REQUEST_HEADERS) {
    const value = req.headers.get(name);
    if (value) headers.set(name, value);
  }
  const cookies = neonAuthCookies(req.headers.get('cookie'));
  if (cookies) headers.set('cookie', cookies);
  // Tells Neon Auth this request comes through a first-party proxy, so OAuth
  // returns a session verifier the Worker can exchange (see @neon/auth/server).
  headers.set('x-neon-auth-middleware', 'true');
  const authorization = req.headers.get('authorization');
  if (authorization) headers.set('authorization', authorization);

  const method = req.method.toUpperCase();
  const body = method === 'GET' || method === 'HEAD' ? undefined : await req.arrayBuffer();

  let res: Response;
  try {
    res = await fetch(upstream.toString(), { method, headers, body, redirect: 'manual' });
  } catch {
    return new Response(JSON.stringify({ ok: false, error: 'auth_unavailable' }), {
      status: 502,
      headers: { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' },
    });
  }

  const outHeaders = new Headers();
  for (const name of ['content-type', 'location']) {
    const value = res.headers.get(name);
    if (value) outHeaders.set(name, value);
  }
  outHeaders.set('cache-control', 'no-store');
  for (const cookie of relayCookies(res)) outHeaders.append('set-cookie', cookie);
  return new Response(res.body, { status: res.status, headers: outHeaders });
}

// --------------------------------------------------------------- session read

const sessionCache = new Map<string, { value: AuthSession | null; until: number }>();

/** Ask the Auth server who owns this cookie. Cached briefly: one page load makes many calls. */
export async function getAuthSession(env: Env, cookieHeader: string, query = ''): Promise<AuthSession | null> {
  if (!cookieHeader) return null;
  const cacheKey = cookieHeader + query;
  const hit = sessionCache.get(cacheKey);
  if (hit && hit.until > Date.now()) return hit.value;

  let value: AuthSession | null = null;
  try {
    const res = await fetch(`${authBase(env)}/get-session${query}`, { headers: { cookie: cookieHeader } });
    if (res.ok) {
      const data = (await res.json().catch(() => null)) as { user?: AuthUser; session?: Record<string, unknown> } | null;
      if (data?.user?.id) value = { user: data.user, session: data.session };
    }
  } catch {
    value = null;
  }
  if (sessionCache.size > 500) sessionCache.clear();
  sessionCache.set(cacheKey, { value, until: Date.now() + 15_000 });
  return value;
}

/**
 * Exchange an OAuth return (verifier in the URL + challenge cookie) for a
 * session. Returns the user and the cookies to set on the browser.
 */
export async function exchangeOAuthSession(req: Request, env: Env, url: URL): Promise<{ user: AuthUser | null; cookies: string[]; status: number }> {
  const upstream = new URL(`${authBase(env)}/get-session`);
  upstream.search = url.search;
  // Mirror the SDK: forward the browser's headers (referer/origin matter to the
  // verifier check), with Neon Auth's cookies and the proxy marker.
  const headers = new Headers();
  for (const name of ['accept', 'origin', 'referer', 'user-agent']) {
    const value = req.headers.get(name);
    if (value) headers.set(name, value);
  }
  headers.set('cookie', neonAuthCookies(req.headers.get('cookie')));
  headers.set('x-neon-auth-middleware', 'true');
  let res: Response;
  try {
    res = await fetch(upstream.toString(), { headers });
  } catch {
    return { user: null, cookies: [], status: 0 };
  }
  const cookies = relayCookies(res);
  let user: AuthUser | null = null;
  if (res.ok) {
    const data = (await res.json().catch(() => null)) as { user?: AuthUser } | null;
    if (data?.user?.id) user = data.user;
  }
  return { user, cookies, status: res.status };
}
