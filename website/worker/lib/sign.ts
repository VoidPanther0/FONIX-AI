// Ed25519 signing of update metadata.
//
// The Worker signs the EXACT JSON string it puts in `signed.payload`. A client
// verifies the signature over those bytes with the public key it ships with
// (GET /api/update/pubkey) and then trusts only what is inside the payload.
// The private key is a Worker secret (UPDATE_SIGNING_KEY); it is never stored
// in a file or in git.

import { b64decode, b64encode, type Env } from './http';

export interface Signed {
  alg: 'Ed25519';
  keyId: string;
  /** Exact string that was signed (JSON). */
  payload: string;
  /** base64 signature over the UTF-8 bytes of `payload`. */
  signature: string;
}

let cachedFor: string | null = null;
let cachedKey: CryptoKey | null = null;

async function privateKey(env: Env): Promise<CryptoKey | null> {
  const raw = env.UPDATE_SIGNING_KEY;
  if (!raw) return null;
  if (cachedKey && cachedFor === raw) return cachedKey;
  try {
    cachedKey = await crypto.subtle.importKey('pkcs8', b64decode(raw), { name: 'Ed25519' }, true, ['sign']);
    cachedFor = raw;
    return cachedKey;
  } catch (e) {
    console.error('signing key import failed', String(e));
    return null;
  }
}

export async function signPayload(env: Env, payload: object): Promise<Signed | null> {
  const key = await privateKey(env);
  if (!key) return null;
  const text = JSON.stringify(payload);
  const sig = await crypto.subtle.sign({ name: 'Ed25519' }, key, new TextEncoder().encode(text));
  return { alg: 'Ed25519', keyId: env.UPDATE_KEY_ID || 'k1', payload: text, signature: b64encode(new Uint8Array(sig)) };
}

/** Raw 32-byte public key, base64. Derived from the private key, so nothing else to configure. */
export async function publicKeyB64(env: Env): Promise<string | null> {
  const key = await privateKey(env);
  if (!key) return null;
  const jwk = (await crypto.subtle.exportKey('jwk', key)) as JsonWebKey;
  if (!jwk.x) return null;
  const std = jwk.x.replace(/-/g, '+').replace(/_/g, '/');
  return std + '='.repeat((4 - (std.length % 4)) % 4);
}
