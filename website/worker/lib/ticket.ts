// Stateless, short-lived, encrypted tickets (AES-256-GCM) for the desktop-app sign-in hand-off.
// The key is the Worker secret APP_TICKET_KEY (base64 of 32 random bytes). No key => no app login.

import { b64decode, b64url, type Env } from './http';

export class TicketKeyMissing extends Error {}

async function key(env: Env): Promise<CryptoKey> {
  const raw = env.APP_TICKET_KEY ? b64decode(env.APP_TICKET_KEY.replace(/-/g, '+').replace(/_/g, '/')) : null;
  if (!raw || raw.length !== 32) throw new TicketKeyMissing('APP_TICKET_KEY is not set (32 random bytes, base64).');
  return crypto.subtle.importKey('raw', raw, 'AES-GCM', false, ['encrypt', 'decrypt']);
}

/** Encrypt a JSON payload; `aad` binds the ciphertext to its purpose ("ticket" or "flow"). */
export async function seal(env: Env, aad: string, payload: Record<string, unknown>): Promise<string> {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const ct = await crypto.subtle.encrypt(
    { name: 'AES-GCM', iv, additionalData: new TextEncoder().encode(aad) },
    await key(env), new TextEncoder().encode(JSON.stringify(payload)),
  );
  const out = new Uint8Array(12 + ct.byteLength);
  out.set(iv); out.set(new Uint8Array(ct), 12);
  return b64url(out);
}

/** Decrypt and check expiry (`exp`, ms epoch). Returns null for anything wrong. */
export async function open(env: Env, aad: string, token: string): Promise<Record<string, any> | null> {
  if (!/^[A-Za-z0-9_-]{30,8192}$/.test(token)) return null;
  const k = await key(env); // missing key must throw, not look like "bad ticket"
  try {
    const bytes = b64decode(token.replace(/-/g, '+').replace(/_/g, '/'));
    const pt = await crypto.subtle.decrypt(
      { name: 'AES-GCM', iv: bytes.slice(0, 12), additionalData: new TextEncoder().encode(aad) }, k, bytes.slice(12),
    );
    const p = JSON.parse(new TextDecoder().decode(pt));
    return p && typeof p.exp === 'number' && p.exp > Date.now() ? p : null;
  } catch {
    return null;
  }
}

/** Constant-time string compare. */
export function safeEqual(a: string, b: string): boolean {
  if (a.length !== b.length) return false;
  let d = 0;
  for (let i = 0; i < a.length; i++) d |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return d === 0;
}

export async function sha256b64url(s: string): Promise<string> {
  return b64url(new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(s))));
}
