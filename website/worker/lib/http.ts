// Small HTTP helpers shared by every route.

export interface Env {
  ASSETS: Fetcher;
  /** R2 bucket holding the full installer EXEs. */
  RELEASES?: R2Bucket;
  /** Secret: pooled Neon Postgres connection string (see worker/lib/neon.ts). */
  DATABASE_URL: string;
  /** Public Neon Auth URL, e.g. https://<endpoint>.neonauth.<region>.aws.neon.tech/<db>/auth */
  NEON_AUTH_BASE_URL: string;
  /** Comma separated allow-list. Enforced here; public.admins mirrors it for display. */
  ADMIN_EMAILS: string;
  UPDATE_KEY_ID?: string;
  /** Secret: base64 PKCS#8 Ed25519 private key. Set with `wrangler secret put`. */
  UPDATE_SIGNING_KEY?: string;
  /** Secret: base64 of 32 random bytes; encrypts desktop-app sign-in tickets. `wrangler secret put APP_TICKET_KEY`. */
  APP_TICKET_KEY?: string;
}

const JSON_HEADERS = { 'content-type': 'application/json; charset=utf-8' };

export function json(data: unknown, status = 200, headers: HeadersInit = {}): Response {
  return new Response(JSON.stringify(data), {
    status,
    headers: { ...JSON_HEADERS, 'cache-control': 'no-store', ...(headers as Record<string, string>) },
  });
}

export function fail(status: number, error: string, message?: string, headers: HeadersInit = {}): Response {
  return json({ ok: false, success: false, error, message: message ?? error }, status, headers);
}

/** CORS for the public, cookie-less endpoints (update feeds, ingest). */
export const PUBLIC_CORS: Record<string, string> = {
  'access-control-allow-origin': '*',
  'access-control-allow-methods': 'GET, POST, OPTIONS',
  'access-control-allow-headers': 'content-type',
  'access-control-max-age': '86400',
};

export function parseCookies(req: Request): Record<string, string> {
  const out: Record<string, string> = {};
  const header = req.headers.get('cookie');
  if (!header) return out;
  for (const part of header.split(';')) {
    const i = part.indexOf('=');
    if (i < 0) continue;
    const k = part.slice(0, i).trim();
    const v = part.slice(i + 1).trim();
    if (k) {
      try { out[k] = decodeURIComponent(v); } catch { out[k] = v; }
    }
  }
  return out;
}

export interface CookieOpts {
  maxAge?: number;
  path?: string;
  secure: boolean;
}

export function serializeCookie(name: string, value: string, o: CookieOpts): string {
  let s = `${name}=${encodeURIComponent(value)}; Path=${o.path ?? '/'}; HttpOnly; SameSite=Lax`;
  if (o.secure) s += '; Secure';
  if (o.maxAge !== undefined) s += `; Max-Age=${Math.max(0, Math.floor(o.maxAge))}`;
  return s;
}

export function clearCookie(name: string, secure: boolean, path = '/'): string {
  return serializeCookie(name, '', { maxAge: 0, path, secure });
}

/** Read a JSON body with a hard size cap. Returns null on bad/oversized input. */
export async function readJson<T = Record<string, unknown>>(req: Request, maxBytes = 64 * 1024): Promise<T | null> {
  const len = Number(req.headers.get('content-length') || 0);
  if (len > maxBytes) return null;
  try {
    const text = await req.text();
    if (text.length > maxBytes) return null;
    const v = JSON.parse(text);
    return v && typeof v === 'object' ? (v as T) : null;
  } catch {
    return null;
  }
}

/**
 * CSRF guard for cookie-authenticated, state-changing requests: the browser must
 * say the request comes from this very site.
 */
export function isSameSiteRequest(req: Request, url: URL): boolean {
  const origin = req.headers.get('origin');
  if (origin) return origin === url.origin;
  const site = req.headers.get('sec-fetch-site');
  return site === 'same-origin' || site === 'none';
}

export function clientIp(req: Request): string {
  return req.headers.get('cf-connecting-ip') || 'unknown';
}

export const isSecure = (url: URL): boolean => url.protocol === 'https:';

// --- tiny in-isolate rate limiter (best effort; each isolate has its own counters) ---
const buckets = new Map<string, { n: number; reset: number }>();

export function rateLimited(key: string, limit: number, windowMs: number): boolean {
  const now = Date.now();
  if (buckets.size > 5000) {
    for (const [k, b] of buckets) if (b.reset < now) buckets.delete(k);
    if (buckets.size > 5000) buckets.clear();
  }
  const b = buckets.get(key);
  if (!b || b.reset < now) {
    buckets.set(key, { n: 1, reset: now + windowMs });
    return false;
  }
  b.n += 1;
  return b.n > limit;
}

export function safeNextPath(v: string | null | undefined, fallback = '/account'): string {
  if (!v || !v.startsWith('/') || v.startsWith('//') || v.includes('\\') || v.includes('\n')) return fallback;
  return v;
}

export function b64encode(bytes: Uint8Array): string {
  let s = '';
  for (let i = 0; i < bytes.length; i++) s += String.fromCharCode(bytes[i]);
  return btoa(s);
}

export function b64decode(b64: string): Uint8Array {
  const bin = atob(b64.replace(/\s+/g, ''));
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

export function b64url(bytes: Uint8Array): string {
  return b64encode(bytes).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

export function hex(bytes: ArrayBuffer): string {
  return [...new Uint8Array(bytes)].map((b) => b.toString(16).padStart(2, '0')).join('');
}
