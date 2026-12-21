// Session handling on top of Neon Auth.
//
// Cookie sessions forward Neon Auth's own cookies (relayed by the Worker), so
// every protected request re-validates with the Auth server, cached briefly.
// The desktop app authenticates with a long-lived device token (Bearer,
// stored hashed in public.device_sessions).

import { b64url, hex, type Env } from './http';
import { getAuthSession, neonAuthCookies, type AuthUser } from './auth';
import { one, sql, sqlAs } from './neon';

export interface Session {
  user: AuthUser;
  token: string;
  /** Set-Cookie headers to attach to the response (only when refreshed). */
  setCookies: string[];
}

export function adminEmails(env: Env): string[] {
  return (env.ADMIN_EMAILS || '')
    .split(',')
    .map((s) => s.trim().toLowerCase())
    .filter(Boolean);
}

/** Server-side admin gate: the signed-in email must be on the allow-list. */
export function isAdmin(env: Env, user: AuthUser): boolean {
  const email = (user.email || '').toLowerCase();
  return Boolean(email) && adminEmails(env).includes(email);
}

export function publicUser(env: Env, user: AuthUser) {
  const avatar = typeof user.image === 'string' ? user.image : '';
  return {
    id: user.id,
    email: user.email || '',
    name: user.name || null,
    avatarUrl: avatar.startsWith('https://') ? avatar.slice(0, 500) : null,
    isAdmin: isAdmin(env, user),
  };
}

export async function getSession(req: Request, env: Env, _url: URL): Promise<Session | null> {
  const cookie = neonAuthCookies(req.headers.get('cookie'));
  if (!cookie) return null;
  const s = await getAuthSession(env, cookie);
  return s ? { user: s.user, token: cookie, setCookies: [] } : null;
}

export async function sha256Hex(value: string): Promise<string> {
  return hex(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(value)));
}

/** Bearer-token variant for the desktop app (device token, no cookies). */
export async function getBearerSession(req: Request, env: Env): Promise<Session | null> {
  const m = /^Bearer\s+([A-Za-z0-9._-]{20,4096})$/.exec(req.headers.get('authorization') || '');
  if (!m) return null;
  // The token lookup runs before the user id is known, so it is a narrowly
  // scoped SECURITY DEFINER function that returns only this token's profile.
  const row = await one<{ id: string; email: string; display_name: string | null; avatar_url: string | null }>(
    env,
    'select id, email, display_name, avatar_url from public.fonix_touch_device_session($1)',
    [await sha256Hex(m[1])],
  );
  if (!row) return null;
  return {
    user: { id: row.id, email: row.email, name: row.display_name, image: row.avatar_url, emailVerified: true },
    token: m[1],
    setCookies: [],
  };
}

/** Mirror a Neon Auth user into public.profiles (the app schema's identity row). */
export async function syncProfile(env: Env, user: AuthUser): Promise<void> {
  await sqlAs(
    env,
    { userId: user.id },
    `insert into public.profiles (id, email, display_name, avatar_url, last_sign_in_at)
     values ($1, $2, $3, $4, now())
     on conflict (id) do update set
       email = excluded.email,
       display_name = coalesce(excluded.display_name, profiles.display_name),
       avatar_url = coalesce(excluded.avatar_url, profiles.avatar_url),
       last_sign_in_at = now()`,
    [user.id, user.email, user.name ?? null, user.image ?? null],
  );
}

/** Mint a long-lived device token for the desktop app; only its hash is stored. */
export async function createDeviceToken(env: Env, userId: string, deviceName: string | null): Promise<string> {
  const token = `fnxd_${b64url(crypto.getRandomValues(new Uint8Array(32)))}`;
  await sqlAs(
    env,
    { userId },
    "insert into public.device_sessions (user_id, token_hash, device_name, expires_at) values ($1, $2, $3, now() + interval '365 days')",
    [userId, await sha256Hex(token), deviceName],
  );
  return token;
}

/**
 * Rotate a device token: the old one is marked rotated (5 minute grace) and a
 * new one is issued for the same user/device. Returns the new token, or null
 * when the old token is expired, revoked or already rotated (replay).
 *
 * Rotation happens before the new identity is known for the request that
 * presents only the old token, so possession of the hash is the authorisation
 * and the operation is a SECURITY DEFINER function (single atomic statement).
 */
export async function rotateDeviceToken(env: Env, token: string, deviceName: string | null): Promise<string | null> {
  const next = `fnxd_${b64url(crypto.getRandomValues(new Uint8Array(32)))}`;
  const row = await one<{ id: string | null }>(
    env,
    'select public.fonix_rotate_device_session($1, $2, $3) as id',
    [await sha256Hex(token), await sha256Hex(next), deviceName],
  );
  return row?.id ? next : null;
}

export async function revokeDeviceToken(env: Env, token: string): Promise<void> {
  await sql(env, 'select public.fonix_revoke_device_session($1)', [await sha256Hex(token)]);
}
