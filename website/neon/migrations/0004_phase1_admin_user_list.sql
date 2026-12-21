-- 0004: admin user list without neon_auth access.
--
-- `fonix_admin_list_users` joined neon_auth."user" only to read its
-- `updatedAt` as the last sign-in time. That forced the runtime role to hold
-- USAGE on the neon_auth schema, which is broader than the admin page needs.
-- `public.profiles.last_sign_in_at` is already maintained by syncProfile() on
-- sign-in, so read it from the application schema instead.
--
-- Safe to re-run: CREATE OR REPLACE.

create or replace function public.fonix_admin_list_users(p_q text, p_limit int, p_offset int)
returns jsonb language sql stable as $$
  select coalesce(jsonb_agg(u order by u.created_at desc), '[]'::jsonb) from (
    select pr.id, pr.email, pr.display_name, pr.created_at,
           pr.last_sign_in_at,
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
    where p_q is null or p_q = ''
       or pr.email ilike '%' || p_q || '%'
       or coalesce(pr.display_name, '') ilike '%' || p_q || '%'
    order by pr.created_at desc
    limit greatest(1, least(coalesce(p_limit, 100), 500)) offset greatest(0, coalesce(p_offset, 0))
  ) u;
$$;
