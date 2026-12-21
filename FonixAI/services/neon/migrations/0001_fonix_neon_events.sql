-- 0001: base table for the Neon integration.
--
-- fonix_neon_events is an append-only event log the app can write to and
-- watch live through Neon Realtime. Realtime needs a stable replica identity
-- (the primary key) and no row-level security on this table.

create table if not exists fonix_neon_events (
  id bigint generated always as identity primary key,
  kind text not null,
  payload jsonb not null default '{}'::jsonb,
  created_at timestamptz not null default now()
);

create index if not exists fonix_neon_events_kind_idx on fonix_neon_events (kind);

comment on table fonix_neon_events is 'Append-only event log used by the Neon Postgres/Realtime integration.';
