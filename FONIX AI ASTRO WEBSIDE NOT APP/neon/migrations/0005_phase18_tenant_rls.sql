-- 0005: Database-enforced tenant isolation (RLS) and transaction-scoped identity.
--
-- Identity model
-- --------------
-- The Worker starts a transaction and sets app.user_id / app.is_admin with
-- set_config(..., true) before running the protected statements. Those settings
-- are transaction-local: PostgreSQL discards them at COMMIT/ROLLBACK, so a
-- pooled connection can never carry one request's tenant into the next.
--
-- Policies read the settings through public.fonix_current_tenant() and
-- public.fonix_is_admin(). A missing/blank setting yields NULL, so a query with
-- no identity returns no rows (fail closed). The application role is a
-- non-owner, NOBYPASSRLS role, so RLS applies to it.
--
-- Privileged operations
-- ---------------------
-- SECURITY DEFINER functions are used only where an operation must legitimately
-- cross tenants (look up/rotate a device token before the user is known), is
-- global infrastructure (rate limits, telemetry ingestion, auth audit), or must
-- claim an unowned licence key. They are owned by the migration role (the table
-- owner), run with a pinned search_path, and are granted only to the app role.
--
-- Table owners and superusers still bypass RLS by PostgreSQL design. Do NOT run
-- the Worker as the owner; that is why the runtime role exists.
--
-- Safe to re-run: add column if not exists, create or replace, drop policy if
-- exists before create, and enable row level security (idempotent).

-- ------------------------------------------------------------- identity helpers
-- Deliberately executable by PUBLIC: they only read the current session's own
-- settings and disclose nothing. Policies need to call them as the querying role.
create or replace function public.fonix_current_tenant()
returns uuid language sql stable as $$
  select nullif(current_setting('app.user_id', true), '')::uuid;
$$;

create or replace function public.fonix_is_admin()
returns boolean language sql stable as $$
  select coalesce(nullif(current_setting('app.is_admin', true), '') = 'true', false);
$$;

-- Feedback becomes user-owned where the caller is signed in; anonymous feedback
-- keeps user_id NULL. Backfill by the email that was captured at submission.
alter table public.feedback add column if not exists user_id uuid;
create index if not exists feedback_user_idx on public.feedback (user_id);
update public.feedback f
   set user_id = p.id
  from public.profiles p
 where f.user_id is null
   and f.email is not null
   and lower(f.email) = lower(p.email);

-- ------------------------------------------------- privileged (cross-tenant) ops
-- Device-token authentication happens before the user id is known, so the
-- lookup cannot be tenant-scoped. It returns only that token's user profile.
create or replace function public.fonix_touch_device_session(p_hash text)
returns table (id uuid, email text, display_name text, avatar_url text)
language sql security definer set search_path = pg_catalog, public as $$
  with s as (
    update public.device_sessions set last_used_at = now()
     where token_hash = p_hash and revoked_at is null
       and (expires_at is null or expires_at > now())
       -- a token rotated moments ago may finish the request that rotated it
       and (rotated_at is null or rotated_at > now() - interval '5 minutes')
     returning user_id
  )
  select p.id, p.email, p.display_name, p.avatar_url
    from s join public.profiles p on p.id = s.user_id;
$$;

create or replace function public.fonix_rotate_device_session(p_old text, p_new text, p_device_name text)
returns text language plpgsql security definer set search_path = pg_catalog, public as $$
declare
  new_id uuid;
begin
  with old as (
    update public.device_sessions set rotated_at = now()
     where token_hash = p_old and revoked_at is null and rotated_at is null
       and (expires_at is null or expires_at > now())
     returning id, user_id, device_name
  )
  insert into public.device_sessions (user_id, token_hash, device_name, expires_at, rotated_from)
  select o.user_id, p_new, coalesce(p_device_name, o.device_name), now() + interval '365 days', o.id
    from old o
  returning id into new_id;
  return new_id::text;
end;
$$;

create or replace function public.fonix_revoke_device_session(p_hash text)
returns void language sql security definer set search_path = pg_catalog, public as $$
  update public.device_sessions
     set revoked_at = now()
   where token_hash = p_hash and revoked_at is null;
$$;

-- Structured auth audit is system data; the caller supplies identifiers only.
create or replace function public.fonix_log_auth_event(
  p_event text, p_user_id uuid, p_email text, p_device_id text,
  p_ip text, p_user_agent text, p_detail jsonb
) returns void language sql security definer set search_path = pg_catalog, public as $$
  insert into public.auth_events (event, user_id, email, device_id, ip, user_agent, detail)
  values (p_event, p_user_id, p_email, p_device_id, p_ip, nullif(p_user_agent, ''), p_detail);
$$;

-- Rate limiting and cleanup are global counters, not tenant data.
create or replace function public.fonix_rate_limit(p_key text, p_limit int, p_window_ms int)
returns boolean language plpgsql security definer set search_path = pg_catalog, public as $$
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

create or replace function public.fonix_rate_limit_cleanup()
returns int language sql security definer set search_path = pg_catalog, public as $$
  with gone as (
    delete from public.rate_limits where expires_at < now() - interval '1 hour' returning 1
  ) select count(*)::int from gone;
$$;

-- Telemetry is write-only from the app and read by admins. The Worker validates
-- and allow-lists every field before calling these, so they cannot store free
-- text the app is not documented to send.
create or replace function public.fonix_ingest_app_events(p jsonb)
returns text[] language plpgsql security definer set search_path = pg_catalog, public as $$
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
returns text[] language plpgsql security definer set search_path = pg_catalog, public as $$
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
returns text[] language plpgsql security definer set search_path = pg_catalog, public as $$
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

-- Feedback is public, but when the caller is signed in the row is attributed to
-- that tenant. Keep the historical one-argument form for rolling deployments.
create or replace function public.fonix_submit_feedback(p jsonb)
returns void language sql security definer set search_path = pg_catalog, public as $$
  insert into public.feedback (message, category, email, app_version, os)
  values (p->>'message', p->>'category', p->>'email', p->>'appVersion', p->>'os');
$$;

create or replace function public.fonix_submit_feedback(p jsonb, p_user_id uuid)
returns void language sql security definer set search_path = pg_catalog, public as $$
  insert into public.feedback (message, category, email, app_version, os, user_id)
  values (p->>'message', p->>'category', p->>'email', p->>'appVersion', p->>'os', p_user_id);
$$;

-- Activation must read an unowned key by hash and claim it for the caller.
create or replace function public.fonix_activate_license(
  p_user_id uuid, p_key text, p_device_id text, p_device_name text
) returns jsonb language plpgsql security definer set search_path = pg_catalog, public as $$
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

-- ------------------------------------------------------------------ row security
-- User-owned tables: the tenant sees and writes only its own rows; admins may
-- read/write everything. Tables differ, so policies are declared per table
-- rather than applied blindly.

alter table public.profiles enable row level security;
drop policy if exists profiles_own_select on public.profiles;
create policy profiles_own_select on public.profiles for select
  using (id = public.fonix_current_tenant());
drop policy if exists profiles_own_insert on public.profiles;
create policy profiles_own_insert on public.profiles for insert
  with check (id = public.fonix_current_tenant());
drop policy if exists profiles_own_update on public.profiles;
create policy profiles_own_update on public.profiles for update
  using (id = public.fonix_current_tenant())
  with check (id = public.fonix_current_tenant());
drop policy if exists profiles_admin_select on public.profiles;
create policy profiles_admin_select on public.profiles for select using (public.fonix_is_admin());
drop policy if exists profiles_admin_insert on public.profiles;
create policy profiles_admin_insert on public.profiles for insert with check (public.fonix_is_admin());
drop policy if exists profiles_admin_update on public.profiles;
create policy profiles_admin_update on public.profiles for update
  using (public.fonix_is_admin()) with check (public.fonix_is_admin());

alter table public.entitlements enable row level security;
drop policy if exists entitlements_own_select on public.entitlements;
create policy entitlements_own_select on public.entitlements for select
  using (user_id = public.fonix_current_tenant());
drop policy if exists entitlements_own_insert on public.entitlements;
create policy entitlements_own_insert on public.entitlements for insert
  with check (user_id = public.fonix_current_tenant());
drop policy if exists entitlements_own_update on public.entitlements;
create policy entitlements_own_update on public.entitlements for update
  using (user_id = public.fonix_current_tenant())
  with check (user_id = public.fonix_current_tenant());
drop policy if exists entitlements_admin_select on public.entitlements;
create policy entitlements_admin_select on public.entitlements for select using (public.fonix_is_admin());
drop policy if exists entitlements_admin_insert on public.entitlements;
create policy entitlements_admin_insert on public.entitlements for insert with check (public.fonix_is_admin());
drop policy if exists entitlements_admin_update on public.entitlements;
create policy entitlements_admin_update on public.entitlements for update
  using (public.fonix_is_admin()) with check (public.fonix_is_admin());

alter table public.device_sessions enable row level security;
drop policy if exists device_sessions_own_select on public.device_sessions;
create policy device_sessions_own_select on public.device_sessions for select
  using (user_id = public.fonix_current_tenant());
drop policy if exists device_sessions_own_insert on public.device_sessions;
create policy device_sessions_own_insert on public.device_sessions for insert
  with check (user_id = public.fonix_current_tenant());
drop policy if exists device_sessions_own_update on public.device_sessions;
create policy device_sessions_own_update on public.device_sessions for update
  using (user_id = public.fonix_current_tenant())
  with check (user_id = public.fonix_current_tenant());
drop policy if exists device_sessions_admin_select on public.device_sessions;
create policy device_sessions_admin_select on public.device_sessions for select using (public.fonix_is_admin());

alter table public.app_data enable row level security;
drop policy if exists app_data_own_select on public.app_data;
create policy app_data_own_select on public.app_data for select
  using (user_id = public.fonix_current_tenant());
drop policy if exists app_data_own_insert on public.app_data;
create policy app_data_own_insert on public.app_data for insert
  with check (user_id = public.fonix_current_tenant());
drop policy if exists app_data_own_update on public.app_data;
create policy app_data_own_update on public.app_data for update
  using (user_id = public.fonix_current_tenant())
  with check (user_id = public.fonix_current_tenant());
drop policy if exists app_data_admin_select on public.app_data;
create policy app_data_admin_select on public.app_data for select using (public.fonix_is_admin());

alter table public.user_characters enable row level security;
drop policy if exists user_characters_own_select on public.user_characters;
create policy user_characters_own_select on public.user_characters for select
  using (user_id = public.fonix_current_tenant());
drop policy if exists user_characters_own_insert on public.user_characters;
create policy user_characters_own_insert on public.user_characters for insert
  with check (user_id = public.fonix_current_tenant());
drop policy if exists user_characters_own_update on public.user_characters;
create policy user_characters_own_update on public.user_characters for update
  using (user_id = public.fonix_current_tenant())
  with check (user_id = public.fonix_current_tenant());
drop policy if exists user_characters_admin_select on public.user_characters;
create policy user_characters_admin_select on public.user_characters for select using (public.fonix_is_admin());

alter table public.onboarding enable row level security;
drop policy if exists onboarding_own_select on public.onboarding;
create policy onboarding_own_select on public.onboarding for select
  using (user_id = public.fonix_current_tenant());
drop policy if exists onboarding_own_insert on public.onboarding;
create policy onboarding_own_insert on public.onboarding for insert
  with check (user_id = public.fonix_current_tenant());
drop policy if exists onboarding_own_update on public.onboarding;
create policy onboarding_own_update on public.onboarding for update
  using (user_id = public.fonix_current_tenant())
  with check (user_id = public.fonix_current_tenant());
drop policy if exists onboarding_admin_select on public.onboarding;
create policy onboarding_admin_select on public.onboarding for select using (public.fonix_is_admin());

alter table public.license_keys enable row level security;
drop policy if exists license_keys_own_select on public.license_keys;
create policy license_keys_own_select on public.license_keys for select
  using (user_id = public.fonix_current_tenant());
drop policy if exists license_keys_admin_select on public.license_keys;
create policy license_keys_admin_select on public.license_keys for select using (public.fonix_is_admin());
drop policy if exists license_keys_admin_insert on public.license_keys;
create policy license_keys_admin_insert on public.license_keys for insert with check (public.fonix_is_admin());
drop policy if exists license_keys_admin_update on public.license_keys;
create policy license_keys_admin_update on public.license_keys for update
  using (public.fonix_is_admin()) with check (public.fonix_is_admin());

alter table public.license_requests enable row level security;
drop policy if exists license_requests_own_select on public.license_requests;
create policy license_requests_own_select on public.license_requests for select
  using (user_id = public.fonix_current_tenant());
drop policy if exists license_requests_own_insert on public.license_requests;
create policy license_requests_own_insert on public.license_requests for insert
  with check (user_id = public.fonix_current_tenant());
drop policy if exists license_requests_admin_select on public.license_requests;
create policy license_requests_admin_select on public.license_requests for select using (public.fonix_is_admin());

alter table public.feedback enable row level security;
drop policy if exists feedback_own_select on public.feedback;
create policy feedback_own_select on public.feedback for select
  using (public.fonix_is_admin() or (user_id is not null and user_id = public.fonix_current_tenant()));
drop policy if exists feedback_admin_update on public.feedback;
create policy feedback_admin_update on public.feedback for update
  using (public.fonix_is_admin()) with check (public.fonix_is_admin());

alter table public.leads enable row level security;
-- Anonymous lead forms are allowed; a signed-in submission is attributed and
-- cannot be written on behalf of another tenant.
drop policy if exists leads_insert on public.leads;
create policy leads_insert on public.leads for insert
  with check (user_id is null or user_id = public.fonix_current_tenant());
drop policy if exists leads_admin_select on public.leads;
create policy leads_admin_select on public.leads for select using (public.fonix_is_admin());

-- Telemetry and audit tables are system-written through the definer functions
-- above and read only by admins. No user-facing SELECT policy exists.
alter table public.app_open_events enable row level security;
drop policy if exists app_open_events_admin_select on public.app_open_events;
create policy app_open_events_admin_select on public.app_open_events for select using (public.fonix_is_admin());

alter table public.run_events enable row level security;
drop policy if exists run_events_admin_select on public.run_events;
create policy run_events_admin_select on public.run_events for select using (public.fonix_is_admin());

alter table public.onboarding_step_events enable row level security;
drop policy if exists onboarding_step_events_admin_select on public.onboarding_step_events;
create policy onboarding_step_events_admin_select on public.onboarding_step_events for select using (public.fonix_is_admin());

alter table public.auth_events enable row level security;
drop policy if exists auth_events_admin_select on public.auth_events;
create policy auth_events_admin_select on public.auth_events for select using (public.fonix_is_admin());

alter table public.admin_audit_log enable row level security;
drop policy if exists admin_audit_log_admin_select on public.admin_audit_log;
create policy admin_audit_log_admin_select on public.admin_audit_log for select using (public.fonix_is_admin());
drop policy if exists admin_audit_log_admin_insert on public.admin_audit_log;
create policy admin_audit_log_admin_insert on public.admin_audit_log for insert with check (public.fonix_is_admin());

-- Global infrastructure: no policies at all, so only the SECURITY DEFINER
-- functions above (owner) can touch these tables.
alter table public.rate_limits enable row level security;

alter table public.admins enable row level security;
drop policy if exists admins_admin_select on public.admins;
create policy admins_admin_select on public.admins for select using (public.fonix_is_admin());

-- ---------------------------------------------------------- public + admin data
-- Update/config/release data is intentionally public to read (the desktop app
-- and website have no session) but only admins may change it.

alter table public.releases enable row level security;
drop policy if exists releases_public_select on public.releases;
create policy releases_public_select on public.releases for select using (true);
drop policy if exists releases_admin_insert on public.releases;
create policy releases_admin_insert on public.releases for insert with check (public.fonix_is_admin());
drop policy if exists releases_admin_update on public.releases;
create policy releases_admin_update on public.releases for update
  using (public.fonix_is_admin()) with check (public.fonix_is_admin());
drop policy if exists releases_admin_delete on public.releases;
create policy releases_admin_delete on public.releases for delete using (public.fonix_is_admin());

alter table public.dynamic_updates enable row level security;
drop policy if exists dynamic_updates_public_select on public.dynamic_updates;
create policy dynamic_updates_public_select on public.dynamic_updates for select using (true);
drop policy if exists dynamic_updates_admin_insert on public.dynamic_updates;
create policy dynamic_updates_admin_insert on public.dynamic_updates for insert with check (public.fonix_is_admin());
drop policy if exists dynamic_updates_admin_update on public.dynamic_updates;
create policy dynamic_updates_admin_update on public.dynamic_updates for update
  using (public.fonix_is_admin()) with check (public.fonix_is_admin());
drop policy if exists dynamic_updates_admin_delete on public.dynamic_updates;
create policy dynamic_updates_admin_delete on public.dynamic_updates for delete using (public.fonix_is_admin());

alter table public.bundle_files enable row level security;
drop policy if exists bundle_files_public_select on public.bundle_files;
create policy bundle_files_public_select on public.bundle_files for select using (true);
drop policy if exists bundle_files_admin_insert on public.bundle_files;
create policy bundle_files_admin_insert on public.bundle_files for insert with check (public.fonix_is_admin());
drop policy if exists bundle_files_admin_delete on public.bundle_files;
create policy bundle_files_admin_delete on public.bundle_files for delete using (public.fonix_is_admin());

alter table public.update_settings enable row level security;
drop policy if exists update_settings_public_select on public.update_settings;
create policy update_settings_public_select on public.update_settings for select using (true);
drop policy if exists update_settings_admin_update on public.update_settings;
create policy update_settings_admin_update on public.update_settings for update
  using (public.fonix_is_admin()) with check (public.fonix_is_admin());

alter table public.payment_config enable row level security;
drop policy if exists payment_config_public_select on public.payment_config;
create policy payment_config_public_select on public.payment_config for select using (true);
drop policy if exists payment_config_admin_insert on public.payment_config;
create policy payment_config_admin_insert on public.payment_config for insert with check (public.fonix_is_admin());
drop policy if exists payment_config_admin_update on public.payment_config;
create policy payment_config_admin_update on public.payment_config for update
  using (public.fonix_is_admin()) with check (public.fonix_is_admin());
