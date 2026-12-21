-- 0002: Phase 1 security primitives.
--
--  * device-session lifecycle: expiry, rotation (with a short grace window),
--    device binding columns;
--  * durable, shared rate limiting for sensitive endpoints;
--  * structured authentication audit events (never tokens or passwords).
--
-- Safe to re-run: IF NOT EXISTS / CREATE OR REPLACE.

-- ------------------------------------------------- device session lifecycle
-- Decision (Phase 1.2): only expiry and rotation are enforced. The earlier
-- device_id / last_ip columns were never written or checked by the Worker, so
-- they are not part of the schema: a half-enforced binding is worse than none.
-- See roadmap.md for the decision record.
alter table public.device_sessions
  add column if not exists expires_at timestamptz,
  add column if not exists rotated_at timestamptz;

create index if not exists device_sessions_expiry_idx
  on public.device_sessions (expires_at) where revoked_at is null;

-- Existing device tokens get a bounded lifetime instead of living forever.
update public.device_sessions
   set expires_at = created_at + interval '365 days'
 where expires_at is null and revoked_at is null;

-- ------------------------------------------------------- durable rate limits
create table if not exists public.rate_limits (
  bucket_key   text primary key,
  window_start timestamptz not null,
  hits         int not null,
  expires_at   timestamptz not null
);
create index if not exists rate_limits_expiry_idx on public.rate_limits (expires_at);

-- Atomic hit-and-check: the upsert takes a row lock, so concurrent requests
-- from every isolate see one shared counter. Returns true when the caller is
-- over the limit for this window.
create or replace function public.fonix_rate_limit(p_key text, p_limit int, p_window_ms int)
returns boolean language plpgsql as $$
declare
  now_ts timestamptz := clock_timestamp();
  win    interval    := make_interval(secs => greatest(coalesce(p_window_ms, 60000), 1000) / 1000.0);
  row    public.rate_limits%rowtype;
begin
  if p_key is null or length(p_key) = 0 or length(p_key) > 300 then
    raise exception 'invalid rate limit key';
  end if;
  if p_limit is null or p_limit < 1 then
    raise exception 'invalid rate limit';
  end if;
  insert into public.rate_limits (bucket_key, window_start, hits, expires_at)
  values (p_key, now_ts, 1, now_ts + win)
  on conflict (bucket_key) do update set
    hits = case when public.rate_limits.window_start + win <= now_ts then 1 else public.rate_limits.hits + 1 end,
    window_start = case when public.rate_limits.window_start + win <= now_ts then now_ts else public.rate_limits.window_start end,
    expires_at = case when public.rate_limits.window_start + win <= now_ts then now_ts + win else public.rate_limits.expires_at end
  returning * into row;
  return row.hits > p_limit;
end;
$$;

-- Called opportunistically by the Worker; expired buckets are useless.
create or replace function public.fonix_rate_limit_cleanup()
returns int language sql as $$
  with gone as (
    delete from public.rate_limits where expires_at < now() - interval '1 hour' returning 1
  ) select count(*)::int from gone;
$$;

-- --------------------------------------------------------- auth audit trail
create table if not exists public.auth_events (
  id         bigint generated always as identity primary key,
  at         timestamptz not null default now(),
  event      text not null,
  user_id    uuid,
  email      text,
  device_id  text,
  ip         text,
  user_agent text,
  detail     jsonb
);
create index if not exists auth_events_at_idx on public.auth_events (at desc);
create index if not exists auth_events_user_idx on public.auth_events (user_id, at desc);
