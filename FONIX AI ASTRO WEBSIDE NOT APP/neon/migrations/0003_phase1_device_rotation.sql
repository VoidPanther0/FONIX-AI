-- 0003: device-token rotation lineage.
--
-- `worker/lib/session.ts` records which device session a rotated token came
-- from (`rotated_from`). The column was missing from 0001/0002, so every
-- rotation failed at runtime. Add it explicitly instead of relying on an
-- application-side workaround.
--
-- Safe to re-run: IF NOT EXISTS.

alter table public.device_sessions
  add column if not exists rotated_from uuid
  references public.device_sessions (id) on delete set null;

create index if not exists device_sessions_rotated_from_idx
  on public.device_sessions (rotated_from);
