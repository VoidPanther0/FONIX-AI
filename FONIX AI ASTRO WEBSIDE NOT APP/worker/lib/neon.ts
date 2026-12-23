// Neon Postgres access for the website Worker.
//
// Uses the HTTP driver from @neondatabase/serverless, which works in the
// Workers runtime (no TCP sockets). DATABASE_URL is a Worker secret holding
// the pooled connection string; migrations use the unpooled one offline.

import { neon } from '@neondatabase/serverless';
import type { Env } from './http';
import { rateLimited } from './http';

export type Row = Record<string, unknown>;

function connectionString(env: Env): string {
  const raw = env.DATABASE_URL || '';
  if (!raw) throw new Error('DATABASE_URL is not configured');
  // libpq-only options the HTTP driver does not understand.
  return raw
    .replace(/([?&])channel_binding=[^&]*/g, '$1')
    .replace(/[?&]$/, '');
}

export function db(env: Env) {
  return neon(connectionString(env));
}

/** Run one parameterised query and return its rows. */
export async function sql<T = Row>(env: Env, query: string, params: unknown[] = []): Promise<T[]> {
  return (await db(env).query(query, params)) as T[];
}

/** Run a query expected to return at most one row. */
export async function one<T = Row>(env: Env, query: string, params: unknown[] = []): Promise<T | null> {
  const rows = await sql<T>(env, query, params);
  return rows[0] ?? null;
}

/**
 * Tenant identity for one database transaction. The Worker derives this from
 * the validated session, never from request input.
 *
 * `set_config(..., true)` is the parameterised form of SET LOCAL: PostgreSQL
 * discards it at COMMIT/ROLLBACK, so a pooled connection cannot leak one
 * request's tenant into the next. Both values are always written (empty string
 * when absent) so an anonymous transaction fails closed instead of inheriting
 * a setting from a previous transaction.
 */
export interface Identity {
  userId?: string | null;
  isAdmin?: boolean;
}

export const IDENTITY_SQL =
  "select set_config('app.user_id', $1, true), set_config('app.is_admin', $2, true)";

const identityParams = (id: Identity): [string, string] => [id.userId ?? '', id.isAdmin ? 'true' : 'false'];

/**
 * Run one query inside a transaction that first establishes the tenant
 * identity. The identity and the protected statement are in the same
 * transaction; this is required for RLS policies.
 */
export async function sqlAs<T = Row>(
  env: Env, identity: Identity, query: string, params: unknown[] = [],
): Promise<T[]> {
  const q = db(env);
  const results = await q.transaction((txn) => [
    txn.query(IDENTITY_SQL, identityParams(identity)),
    txn.query(query, params),
  ]);
  return (results[1] ?? []) as T[];
}

/** Same as sqlAs, returning at most one row. */
export async function oneAs<T = Row>(
  env: Env, identity: Identity, query: string, params: unknown[] = [],
): Promise<T | null> {
  const rows = await sqlAs<T>(env, identity, query, params);
  return rows[0] ?? null;
}

/**
 * Shared rate limit (public.fonix_rate_limit, one atomic row per bucket).
 * Returns true when the caller is over the limit. If the database is
 * unavailable it degrades to the isolate-local counter instead of failing open.
 */
export async function rateLimit(env: Env, key: string, limit: number, windowMs: number): Promise<boolean> {
  try {
    const row = await one<{ limited: boolean }>(env, 'select public.fonix_rate_limit($1, $2, $3) as limited', [key, limit, windowMs]);
    return row?.limited === true;
  } catch (e) {
    console.warn('rate limit store unavailable; using in-memory fallback', (e as Error)?.message);
    return rateLimited(key, limit, windowMs);
  }
}

export interface AuthEvent {
  event: string;
  userId?: string | null;
  email?: string | null;
  deviceId?: string | null;
  ip?: string | null;
  userAgent?: string | null;
  detail?: Record<string, unknown> | null;
}

/**
 * Structured authentication audit event. Best effort: an audit write must never
 * break sign-in. Callers pass identifiers only - never a password or a token.
 */
export async function logAuthEvent(env: Env, e: AuthEvent): Promise<void> {
  try {
    await sql(
      env,
      'select public.fonix_log_auth_event($1, $2, $3, $4, $5, $6, $7::jsonb)',
      [e.event, e.userId ?? null, e.email ?? null, e.deviceId ?? null, e.ip ?? null, (e.userAgent || '').slice(0, 200) || null,
        e.detail ? JSON.stringify(e.detail) : null],
    );
  } catch (err) {
    console.warn('auth event not stored', e.event, (err as Error)?.message);
  }
}
