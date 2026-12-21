-- Fonix backend schema on Neon (Lakebase Postgres).
--
-- Replaces the Supabase schema the website Worker used to talk to through
-- PostgREST/GoTrue. The Worker connects with the project's Postgres connection
-- string and calls these tables/functions directly; users are managed by
-- Neon Auth (Better Auth) in the neon_auth schema and identified by uuid.
--
-- Apply with:  npm run neon:migrate   (from the repo root)
-- or paste into the Neon SQL editor / MCP run_sql.
--
-- Safe to re-run: everything is IF NOT EXISTS / CREATE OR REPLACE.

create extension if not exists pgcrypto;

-- ---------------------------------------------------------------- identities
-- One row per signed-in user, mirrored from Neon Auth on first use.
create table if not exists public.profiles (
  id              uuid primary key,
  email           text not null,
  display_name    text,
  avatar_url      text,
  provider        text,
  created_at      timestamptz not null default now(),
  last_sign_in_at timestamptz
);
create unique index if not exists profiles_email_key on public.profiles (lower(email));

create table if not exists public.entitlements (
  user_id    uuid primary key references public.profiles (id) on delete cascade,
  plan       text,
  status     text not null default 'none',
  period_end timestamptz,
  updated_at timestamptz not null default now()
);

alter table public.profiles add column if not exists data jsonb;

-- Offline-first desktop stores mirrored to the cloud (notes, chats, settings...).
create table if not exists public.app_data (
  user_id    uuid not null,
  kind       text not null,
  id         text not null,
  payload    jsonb,
  updated_at timestamptz not null default now(),
  primary key (user_id, kind, id)
);

create table if not exists public.leads (
  id         uuid primary key default gen_random_uuid(),
  user_id    uuid,
  email      text,
  source     text,
  payload    jsonb,
  created_at timestamptz not null default now()
);

create table if not exists public.onboarding (
  user_id    uuid primary key,
  step       text,
  progress   jsonb,
  completed  boolean not null default false,
  updated_at timestamptz not null default now()
);

-- Which character a paid user is running (id only, never the prompt or name).
create table if not exists public.user_characters (
  user_id    uuid primary key,
  email      text,
  character  text not null,
  picked     boolean not null default false,
  updated_at timestamptz not null default now()
);

-- Second admin gate besides the Worker's ADMIN_EMAILS allow-list (display only).
create table if not exists public.admins (
  email      text primary key,
  role       text not null default 'admin',
  active     boolean not null default true,
  created_at timestamptz not null default now()
);
insert into public.admins (email, role) values ('sachinsap20@gmail.com', 'admin')
  on conflict (email) do nothing;

-- Long-lived per-device tokens for the desktop app (Bearer, hashed at rest).
create table if not exists public.device_sessions (
  id           uuid primary key default gen_random_uuid(),
  user_id      uuid not null,
  token_hash   text not null unique,
  device_name  text,
  created_at   timestamptz not null default now(),
  last_used_at timestamptz,
  revoked_at   timestamptz
);
create index if not exists device_sessions_user_idx on public.device_sessions (user_id);

-- ------------------------------------------------------------------- updates
create table if not exists public.releases (
  id                    uuid primary key default gen_random_uuid(),
  version               text not null,
  platform              text not null default 'win32' check (platform in ('win32','darwin','linux')),
  channel               text not null default 'stable' check (channel in ('stable','beta')),
  notes                 text not null default '',
  download_url          text not null,
  release_page_url      text,
  file_name             text,
  size_bytes            bigint,
  sha256                text,
  mandatory             boolean not null default false,
  min_supported_version text,
  rollout_percent       int not null default 100 check (rollout_percent between 0 and 100),
  published             boolean not null default false,
  published_at          timestamptz,
  created_by            text,
  created_at            timestamptz not null default now(),
  updated_at            timestamptz not null default now(),
  unique (version, platform, channel),
  constraint published_needs_sha check (not published or sha256 is not null)
);

create table if not exists public.dynamic_updates (
  id              uuid primary key default gen_random_uuid(),
  version         text not null,
  channel         text not null default 'stable' check (channel in ('stable','beta')),
  patch_kind      text not null default 'ui-bundle' check (patch_kind in ('ui-bundle','js-patch')),
  target_min_app  text not null,
  target_max_app  text,
  bundle_path     text,
  bundle_url      text,
  bundle_data     bytea,
  bundle_type     text,
  sha256          text not null,
  size_bytes      bigint,
  notes           text not null default '',
  rollout_percent int not null default 100 check (rollout_percent between 0 and 100),
  enabled         boolean not null default false,
  kill_switch     boolean not null default false,
  published_at    timestamptz,
  created_by      text,
  created_at      timestamptz not null default now(),
  updated_at      timestamptz not null default now(),
  unique (version, channel)
);

create table if not exists public.bundle_files (
  path         text primary key,
  data_b64     text not null,
  content_type text,
  sha256       text not null,
  size_bytes   bigint not null,
  created_at   timestamptz not null default now()
);

create table if not exists public.update_settings (
  id                      int primary key default 1 check (id = 1),
  exe_updates_enabled     boolean not null default true,
  dynamic_updates_enabled boolean not null default true,
  message                 text,
  updated_at              timestamptz not null default now(),
  updated_by              text
);
insert into public.update_settings (id) values (1) on conflict (id) do nothing;

-- Public site/app configuration (plans, prices, payment methods, support).
create table if not exists public.payment_config (
  id         text primary key,
  payload    jsonb not null default '{}'::jsonb,
  updated_at timestamptz not null default now()
);
insert into public.payment_config (id) values ('default') on conflict (id) do nothing;

-- ------------------------------------------------------------------ licenses
create table if not exists public.license_keys (
  id            bigint generated always as identity primary key,
  key_hash      text not null unique,
  key_hint      text not null,
  plan          text not null default 'monthly',
  status        text not null default 'active' check (status in ('active','revoked')),
  duration_days int,
  expires_at    timestamptz,
  user_id       uuid,
  email         text,
  device_id     text,
  device_name   text,
  note          text,
  created_by    text,
  created_at    timestamptz not null default now(),
  activated_at  timestamptz,
  revoked_at    timestamptz
);
create index if not exists license_keys_user_idx on public.license_keys (user_id);
create index if not exists license_keys_device_idx on public.license_keys (device_id);

create table if not exists public.license_requests (
  id            bigint generated always as identity primary key,
  user_id       uuid not null,
  device_id     text not null,
  note          text,
  duration_days int not null default 3,
  created_at    timestamptz not null default now()
);
create index if not exists license_requests_user_idx on public.license_requests (user_id, created_at desc);

-- ------------------------------------------------------------------- support
create table if not exists public.feedback (
  id          uuid primary key default gen_random_uuid(),
  message     text not null,
  category    text,
  email       text,
  app_version text,
  os          text,
  status      text not null default 'new',
  admin_notes text,
  created_at  timestamptz not null default now()
);

create table if not exists public.admin_audit_log (
  id            bigint generated always as identity primary key,
  admin_email   text,
  admin_user_id uuid,
  action        text not null,
  target_type   text,
  target_id     text,
  before_json   jsonb,
  after_json    jsonb,
  created_at    timestamptz not null default now()
);

-- ---------------------------------------------------------------- telemetry
create table if not exists public.app_open_events (
  id              uuid primary key,
  email           text,
  device_id       text,
  app_version     text,
  platform        text,
  os_version      text,
  opened_at       timestamptz not null default now(),
  session_seconds int
);
create index if not exists app_open_events_time_idx on public.app_open_events (opened_at desc);

create table if not exists public.run_events (
  id          uuid primary key,
  email       text,
  device_id   text,
  app_version text,
  at          timestamptz not null default now(),
  mode        text,
  route       text,
  trigger     text,
  origin      text,
  status      text,
  error_kind  text,
  steps       int default 0,
  tool_calls  int default 0,
  tool_errors int default 0,
  held        int default 0,
  refused     int default 0,
  duration_ms int,
  tools       jsonb
);
create index if not exists run_events_time_idx on public.run_events (at desc);

create table if not exists public.onboarding_step_events (
  id          uuid primary key,
  step        text not null,
  from_step   text,
  from_seconds int,
  detail      text,
  character   text,
  device      text,
  app_version text,
  at          timestamptz not null default now()
);
create index if not exists onboarding_step_events_time_idx on public.onboarding_step_events (at desc);

-- =================================================================== functions
-- Licence helpers -----------------------------------------------------------

-- Turns a plaintext key into the stored sha256 hash.
create or replace function public.fonix_key_hash(p_key text)
returns text language sql immutable as $$
  select encode(digest(upper(trim(p_key)), 'sha256'), 'hex');
$$;

-- The signed-in user's current licence (or null when they have none).
create or replace function public.fonix_license_status(p_user_id uuid, p_device_id text)
returns jsonb language sql stable as $$
  select jsonb_build_object(
    'active',       k.status = 'active' and (k.expires_at is null or k.expires_at > now()),
    'plan',         k.plan,
    'device_match', k.device_id is not null and k.device_id = p_device_id,
    'key_hint',     k.key_hint,
    'key_value',    null,
    'device_name',  k.device_name,
    'expires_at',   k.expires_at,
    'days_left',    case when k.expires_at is null then null
                         else greatest(0, ceil(extract(epoch from (k.expires_at - now())) / 86400))::int end,
    'duration_days', k.duration_days,
    'expired',      k.expires_at is not null and k.expires_at <= now()
  )
  from public.license_keys k
  where k.user_id = p_user_id
  order by k.created_at desc
  limit 1;
$$;

-- One key = one account = one device. Returns {ok, code, plan}.
create or replace function public.fonix_activate_license(
  p_user_id uuid, p_key text, p_device_id text, p_device_name text
) returns jsonb language plpgsql as $$
declare
  k public.license_keys%rowtype;
begin
  select * into k from public.license_keys
   where key_hash = public.fonix_key_hash(p_key)
   for update;
  if not found then return jsonb_build_object('ok', false, 'code', 'invalid_key'); end if;
  if k.status = 'revoked' then return jsonb_build_object('ok', false, 'code', 'revoked'); end if;
  if k.expires_at is not null and k.expires_at <= now() then return jsonb_build_object('ok', false, 'code', 'expired'); end if;
  if k.user_id is not null and k.user_id <> p_user_id then
    return jsonb_build_object('ok', false, 'code', 'key_in_use');
  end if;
  if k.device_id is not null and k.device_id <> p_device_id then
    return jsonb_build_object('ok', false, 'code', 'device_mismatch');
  end if;

  update public.license_keys set
    user_id      = p_user_id,
    device_id    = p_device_id,
    device_name  = coalesce(p_device_name, device_name),
    activated_at = coalesce(activated_at, now()),
    expires_at   = coalesce(expires_at, case when duration_days is null then null else now() + make_interval(days => duration_days) end)
  where id = k.id
  returning * into k;

  insert into public.entitlements (user_id, plan, status, period_end, updated_at)
  values (p_user_id, k.plan, case when k.expires_at is null then 'lifetime' else 'active' end, k.expires_at, now())
  on conflict (user_id) do update set
    plan = excluded.plan, status = excluded.status, period_end = excluded.period_end, updated_at = now();

  return jsonb_build_object('ok', true, 'code', 'ok', 'plan', k.plan);
end;
$$;

-- What the account page may request next (3-day keys, one request per 3 days).
create or replace function public.fonix_request_status(p_user_id uuid)
returns jsonb language plpgsql stable as $$
declare
  lic public.license_keys%rowtype;
  req public.license_requests%rowtype;
  cooldown int := 3;
begin
  select * into lic from public.license_keys
   where user_id = p_user_id and status = 'active'
     and (expires_at is null or expires_at > now())
   order by created_at desc limit 1;
  select * into req from public.license_requests
   where user_id = p_user_id order by created_at desc limit 1;
  return jsonb_build_object(
    'can_request',       not found or req.created_at + make_interval(days => cooldown) <= now(),
    'last_request_at',   case when req.id is null then null else req.created_at end,
    'next_request_at',   case when req.id is null then null else req.created_at + make_interval(days => cooldown) end,
    'cooldown_days',     cooldown,
    'duration_days',     cooldown,
    'has_active_license', lic.id is not null,
    'license_expires_at', lic.expires_at
  );
end;
$$;

create or replace function public.fonix_request_license(p_user_id uuid, p_device_id text, p_note text)
returns jsonb language plpgsql as $$
declare
  lic public.license_keys%rowtype;
  last_req timestamptz;
begin
  select * into lic from public.license_keys
   where user_id = p_user_id and status = 'active'
     and (expires_at is null or expires_at > now())
   order by created_at desc limit 1;
  if lic.id is not null then
    return jsonb_build_object('ok', false, 'code', 'active_license', 'expires_at', lic.expires_at);
  end if;
  select max(created_at) into last_req from public.license_requests where user_id = p_user_id;
  if last_req is not null and last_req + interval '3 days' > now() then
    return jsonb_build_object('ok', false, 'code', 'cooldown', 'next_request_at', last_req + interval '3 days');
  end if;
  insert into public.license_requests (user_id, device_id, note, duration_days)
  values (p_user_id, p_device_id, p_note, 3);
  return jsonb_build_object('ok', true, 'duration_days', 3, 'next_request_at', now() + interval '3 days');
end;
$$;

-- Admin licence helpers ------------------------------------------------------

-- Generates FNX-XXXX-XXXX-XXXX-XXXX keys (unambiguous alphabet) and stores only
-- their hashes. The plaintext is returned once, in the result.
create or replace function public.fonix_admin_create_keys(
  p_count int, p_plan text, p_note text default null, p_device_id text default null,
  p_email text default null, p_duration_days int default null, p_admin text default null
) returns jsonb language plpgsql as $$
declare
  alphabet text := 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789';
  out jsonb := '[]'::jsonb;
  raw_key text;
  i int; j int; g int;
  grp text;
  expires timestamptz;
begin
  if p_count < 1 or p_count > 100 then raise exception 'count must be 1-100'; end if;
  expires := case when p_duration_days is null then null else now() + make_interval(days => p_duration_days) end;
  for i in 1..p_count loop
    raw_key := 'FNX';
    for g in 1..4 loop
      grp := '';
      for j in 1..4 loop
        grp := grp || substr(alphabet, 1 + floor(random() * length(alphabet))::int, 1);
      end loop;
      raw_key := raw_key || '-' || grp;
    end loop;
    insert into public.license_keys
      (key_hash, key_hint, plan, duration_days, expires_at, device_id, email, note, created_by)
    values
      (public.fonix_key_hash(raw_key), 'FNX-****-****-****-' || right(raw_key, 4),
       p_plan, p_duration_days, expires, p_device_id, p_email, p_note, p_admin);
    out := out || jsonb_build_array(jsonb_build_object(
      'key', raw_key, 'hint', 'FNX-****-****-****-' || right(raw_key, 4),
      'plan', p_plan, 'duration_days', p_duration_days, 'expires_at', expires));
  end loop;
  return out;
end;
$$;

create or replace function public.fonix_admin_list_licenses()
returns jsonb language sql stable as $$
  select coalesce(jsonb_agg(x order by x.created_at desc), '[]'::jsonb) from (
    select id, key_hint, plan, status, duration_days, expires_at, user_id, email,
           device_id, device_name, note, created_at, activated_at, revoked_at
    from public.license_keys order by created_at desc limit 500
  ) x;
$$;

create or replace function public.fonix_admin_extend_license(p_id bigint, p_days int)
returns jsonb language plpgsql as $$
declare k public.license_keys%rowtype;
begin
  select * into k from public.license_keys where id = p_id for update;
  if not found then return jsonb_build_object('ok', false, 'code', 'not_found'); end if;
  if k.status = 'revoked' then return jsonb_build_object('ok', false, 'code', 'revoked'); end if;
  if k.duration_days is null and k.expires_at is null then
    return jsonb_build_object('ok', false, 'code', 'lifetime');
  end if;
  update public.license_keys
     set expires_at = greatest(coalesce(expires_at, now()), now()) + make_interval(days => p_days)
   where id = p_id;
  return jsonb_build_object('ok', true, 'id', p_id, 'days', p_days);
end;
$$;

create or replace function public.fonix_admin_revoke_license(p_id bigint)
returns jsonb language plpgsql as $$
begin
  update public.license_keys set status = 'revoked', revoked_at = now() where id = p_id;
  if not found then return jsonb_build_object('ok', false, 'code', 'not_found'); end if;
  return jsonb_build_object('ok', true, 'id', p_id);
end;
$$;

create or replace function public.fonix_admin_reset_device(p_id bigint)
returns jsonb language plpgsql as $$
begin
  update public.license_keys set device_id = null, device_name = null where id = p_id;
  if not found then return jsonb_build_object('ok', false, 'code', 'not_found'); end if;
  return jsonb_build_object('ok', true, 'id', p_id);
end;
$$;

-- Admin user list: profile + entitlement + licence, filtered by email/name.
create or replace function public.fonix_admin_list_users(p_q text, p_limit int, p_offset int)
returns jsonb language sql stable as $$
  select coalesce(jsonb_agg(u order by u.created_at desc), '[]'::jsonb) from (
    select pr.id, pr.email, pr.display_name, pr.created_at,
           au."updatedAt" as last_sign_in_at,
           'google'::text as provider,
           en.plan, en.status, en.period_end,
           lk.id::text as license_id, lk.key_hint, lk.status as license_status, lk.expires_at as license_expires_at,
           case when lk.expires_at is null then null
                else greatest(0, ceil(extract(epoch from (lk.expires_at - now())) / 86400))::int end as license_days_left,
           lk.device_id as bound_device_id, lk.device_name,
           null::timestamptz as last_open_at, null::text as last_device_id, null::text as last_app_version
    from public.profiles pr
    left join public.entitlements en on en.user_id = pr.id
    left join lateral (
      select * from public.license_keys x where x.user_id = pr.id order by x.created_at desc limit 1
    ) lk on true
    left join neon_auth."user" au on au.id = pr.id
    where p_q is null or p_q = ''
       or pr.email ilike '%' || p_q || '%'
       or coalesce(pr.display_name, '') ilike '%' || p_q || '%'
    order by pr.created_at desc
    limit greatest(1, least(coalesce(p_limit, 100), 500)) offset greatest(0, coalesce(p_offset, 0))
  ) u;
$$;

create or replace function public.fonix_admin_overview_stats()
returns jsonb language sql stable as $$
  select jsonb_build_object(
    'users_total',           (select count(*) from public.profiles),
    'new_users_7d',          (select count(*) from public.profiles where created_at >= now() - interval '7 days'),
    'licenses_active',       (select count(*) from public.license_keys where status = 'active' and (expires_at is null or expires_at > now())),
    'licenses_unused',       (select count(*) from public.license_keys where user_id is null and status = 'active'),
    'licenses_expiring_7d',  (select count(*) from public.license_keys where status = 'active' and expires_at between now() and now() + interval '7 days'),
    'licenses_expired',      (select count(*) from public.license_keys where expires_at is not null and expires_at <= now()),
    'requests_pending',      (select count(*) from public.license_requests r
                               where not exists (select 1 from public.license_keys k where k.user_id = r.user_id and k.status = 'active'
                                                 and (k.expires_at is null or k.expires_at > now()))),
    'signups_by_day',        (select coalesce(jsonb_agg(jsonb_build_object('day', to_char(d.day, 'YYYY-MM-DD'), 'n', d.n) order by d.day), '[]'::jsonb)
                               from (
                                 select gs::date as day, count(p.id) as n
                                 from generate_series(current_date - 29, current_date, interval '1 day') gs
                                 left join public.profiles p on p.created_at::date = gs::date
                                 group by gs
                               ) d),
    'activations_by_day',    (select coalesce(jsonb_agg(jsonb_build_object('day', to_char(d.day, 'YYYY-MM-DD'), 'n', d.n) order by d.day), '[]'::jsonb)
                               from (
                                 select gs::date as day, count(k.id) as n
                                 from generate_series(current_date - 29, current_date, interval '1 day') gs
                                 left join public.license_keys k on k.activated_at::date = gs::date
                                 group by gs
                               ) d)
  );
$$;

-- Telemetry ingestion -------------------------------------------------------

create or replace function public.fonix_ingest_app_events(p jsonb)
returns text[] language plpgsql as $$
declare e jsonb; done text[] := '{}';
begin
  for e in select * from jsonb_array_elements(coalesce(p, '[]'::jsonb)) loop
    if e->>'type' = 'close' then
      update public.app_open_events
         set session_seconds = coalesce((e->>'sessionSeconds')::int, session_seconds)
       where id = (e->>'id')::uuid;
    else
      insert into public.app_open_events (id, email, device_id, app_version, platform, os_version, opened_at)
      values ((e->>'id')::uuid, e->>'email', e->>'deviceId', e->>'appVersion', e->>'platform', e->>'osVersion',
              coalesce((e->>'openedAt')::timestamptz, now()))
      on conflict (id) do nothing;
    end if;
    done := done || (e->>'id');
  end loop;
  return done;
end;
$$;

create or replace function public.fonix_ingest_run_events(p jsonb)
returns text[] language plpgsql as $$
declare e jsonb; done text[] := '{}';
begin
  for e in select * from jsonb_array_elements(coalesce(p, '[]'::jsonb)) loop
    insert into public.run_events (id, email, device_id, app_version, at, mode, route, trigger, origin, status,
                                   error_kind, steps, tool_calls, tool_errors, held, refused, duration_ms, tools)
    values ((e->>'id')::uuid, e->>'email', e->>'deviceId', e->>'appVersion',
            coalesce((e->>'at')::timestamptz, now()), e->>'mode', e->>'route', e->>'trigger', e->>'origin', e->>'status',
            coalesce(e->>'errorKind', ''), coalesce((e->>'steps')::int, 0), coalesce((e->>'toolCalls')::int, 0),
            coalesce((e->>'toolErrors')::int, 0), coalesce((e->>'held')::int, 0), coalesce((e->>'refused')::int, 0),
            (e->>'durationMs')::int, e->'tools')
    on conflict (id) do nothing;
    done := done || (e->>'id');
  end loop;
  return done;
end;
$$;

create or replace function public.fonix_ingest_onboarding(p jsonb)
returns text[] language plpgsql as $$
declare e jsonb; done text[] := '{}';
begin
  for e in select * from jsonb_array_elements(coalesce(p, '[]'::jsonb)) loop
    insert into public.onboarding_step_events (id, step, from_step, from_seconds, detail, character, device, app_version, at)
    values ((e->>'id')::uuid, e->>'step', e->>'from', (e->>'fromSeconds')::int, e->>'detail', e->>'character',
            e->>'device', e->>'appVersion', coalesce((e->>'at')::timestamptz, now()))
    on conflict (id) do nothing;
    done := done || (e->>'id');
  end loop;
  return done;
end;
$$;

create or replace function public.fonix_submit_feedback(p jsonb)
returns void language sql as $$
  insert into public.feedback (message, category, email, app_version, os)
  values (p->>'message', p->>'category', p->>'email', p->>'appVersion', p->>'os');
$$;
