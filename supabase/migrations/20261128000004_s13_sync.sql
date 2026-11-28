-- block it. S13: device sync (check-in, command poll), audited partner
-- removal, tamper sweep (pg_cron) and Realtime for commands.
--
-- The device talks to the server only through its own session (anonymous
-- sign-in) and these functions; every answer carries the server clock so
-- command expiry never depends on the PC's clock.

-- ------------------------------------------------------------ device_events
-- `detail`: one short word (or a few, comma-separated) that explains the
-- kind: service_stop {shutdown, sleep, stop}, service_start {clean,
-- unclean, wake}, tamper {silent, service_gap}, protection_off {hosts,
-- browser_policies, dns}, settings_changed {section names}. Never free text.
alter table public.device_events
  add column detail text check (detail ~ '^[a-z_]{1,32}(,[a-z_]{1,32}){0,7}$');

alter table public.device_events drop constraint device_events_kind_check;
alter table public.device_events add constraint device_events_kind_check check (kind in (
  'block', 'unblock_request', 'service_start', 'service_stop',
  'uninstall_started', 'uninstall_refused', 'paused', 'resumed',
  'protection_off', 'password_reset', 'struggling', 'tamper',
  'settings_changed', 'password_changed', 'remote_off', 'partner_removed'));

grant insert (detail) on public.device_events to authenticated;

-- ------------------------------------------------------------------ devices
-- When the tamper sweep last flagged this device as silent (re-armed by
-- the next check-in: flagged only once per silence).
alter table public.devices add column silent_flagged_at timestamptz;

-- ---------------------------------------------------------- partner_notices
-- Tells a partner something about a device they can no longer see (they
-- were removed by the device). Written only by SECURITY DEFINER functions.
create table public.partner_notices (
  id          bigint generated always as identity primary key,
  partner_id  uuid not null references auth.users (id) on delete cascade,
  device_name text not null check (char_length(device_name) between 1 and 64),
  kind        text not null check (kind in ('removed_by_device')),
  created_at  timestamptz not null default now()
);
create index partner_notices_partner_idx on public.partner_notices (partner_id, created_at desc);
alter table public.partner_notices enable row level security;
revoke all on public.partner_notices from anon, authenticated;
grant select, delete on public.partner_notices to authenticated;
create policy partner_notices_own on public.partner_notices for select to authenticated
  using (partner_id = (select auth.uid()));
create policy partner_notices_delete_own on public.partner_notices for delete to authenticated
  using (partner_id = (select auth.uid()));

-- ------------------------------------------------------------------- RPCs

-- Device: heartbeat + what it mirrors locally (partners, pending count),
-- with the server clock. Called every 5 min (remote.heartbeat_secs).
create function public.device_checkin(p_app_version text default null)
returns jsonb
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_device uuid := private.my_device_id();
  v_now    timestamptz := now();
begin
  if v_device is null then
    raise exception 'not a device' using errcode = '42501';
  end if;
  update public.devices
     set last_seen_at = v_now,
         app_version = coalesce(left(p_app_version, 32), app_version)
   where id = v_device;
  return jsonb_build_object(
    'now_ms', (extract(epoch from v_now) * 1000)::bigint,
    'partners', coalesce((
      select jsonb_agg(jsonb_build_object(
               'partner_id', p.partner_id,
               'display_name', p.display_name,
               'role', p.role,
               'paired_at_ms', (extract(epoch from p.paired_at) * 1000)::bigint)
             order by p.paired_at)
        from public.partnerships p where p.device_id = v_device), '[]'::jsonb),
    'pending', (select count(*) from public.commands c
                 where c.device_id = v_device and c.status = 'pending'));
end $$;

-- Device: its pending commands in seq order, with expiry in Unix ms and
-- the server clock to judge it by.
create function public.device_pending_commands()
returns jsonb
language plpgsql stable security definer set search_path = '' as $$
declare
  v_device uuid := private.my_device_id();
begin
  if v_device is null then
    raise exception 'not a device' using errcode = '42501';
  end if;
  return jsonb_build_object(
    'now_ms', (extract(epoch from now()) * 1000)::bigint,
    'commands', coalesce((
      select jsonb_agg(jsonb_build_object(
               'id', c.id, 'seq', c.seq, 'kind', c.kind, 'payload', c.payload,
               'issued_by', c.issued_by, 'signature', c.signature,
               'expires_at_ms', (extract(epoch from c.expires_at) * 1000)::bigint)
             order by c.seq)
        from (select * from public.commands
               where device_id = v_device and status = 'pending'
               order by seq limit 50) c), '[]'::jsonb));
end $$;

-- Device: drop a partner. Audited: the device's other partners see a
-- `partner_removed` event, and the removed partner gets a notice.
create function public.device_remove_partner(p_partner uuid)
returns void
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_device uuid := private.my_device_id();
  v_name   text;
begin
  if v_device is null then
    raise exception 'not a device' using errcode = '42501';
  end if;
  delete from public.partnerships where device_id = v_device and partner_id = p_partner;
  if not found then
    raise exception 'no such partner' using errcode = 'P0002';
  end if;
  select name into v_name from public.devices where id = v_device;
  insert into public.partner_notices (partner_id, device_name, kind)
  values (p_partner, v_name, 'removed_by_device');
  insert into public.device_events (device_id, kind, occurred_at)
  values (v_device, 'partner_removed', now());
  -- Their quotes and verse picks for this device go with the pairing (FK cascade).
end $$;

revoke all on function public.device_checkin(text), public.device_pending_commands(),
  public.device_remove_partner(uuid) from public, anon;
grant execute on function public.device_checkin(text), public.device_pending_commands(),
  public.device_remove_partner(uuid) to authenticated;

-- ------------------------------------------------------------ tamper sweep
-- Flags devices that went silent for > 30 min after being online, unless
-- the last thing they said was a clean goodbye (shutdown, sleep, an
-- approved uninstall, or online features turned off with the password).
-- One `tamper/silent` event per silence; the next check-in re-arms it.
create function private.tamper_sweep()
returns integer
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_count integer := 0;
  r record;
begin
  for r in
    select d.id
      from public.devices d
     where d.last_seen_at is not null
       and d.last_seen_at < now() - interval '30 minutes'
       and (d.silent_flagged_at is null or d.silent_flagged_at < d.last_seen_at)
       and not coalesce((
         select (e.kind = 'service_stop' and e.detail in ('shutdown', 'sleep'))
             or e.kind in ('uninstall_started', 'remote_off')
           from public.device_events e
          where e.device_id = d.id
            and e.kind in ('service_start', 'service_stop', 'uninstall_started', 'remote_off')
          order by e.occurred_at desc, e.id desc
          limit 1), false)
     for update of d skip locked
  loop
    insert into public.device_events (device_id, kind, detail, occurred_at)
    values (r.id, 'tamper', 'silent', now());
    update public.devices set silent_flagged_at = now() where id = r.id;
    v_count := v_count + 1;
  end loop;
  return v_count;
end $$;
revoke all on function private.tamper_sweep() from public, anon, authenticated;

-- Every 5 minutes on the hosted project (pg_cron is free on Supabase).
-- Skipped where pg_cron isn't available (the PGlite tests call the sweep
-- directly).
do $$
begin
  if exists (select 1 from pg_available_extensions where name = 'pg_cron') then
    create extension if not exists pg_cron;
    perform cron.schedule('blockit-tamper-sweep', '*/5 * * * *', 'select private.tamper_sweep()');
  end if;
end $$;

-- ------------------------------------------------------------------ Realtime
-- The device listens for INSERTs on its commands (a wake-up; it then
-- polls). Partnerships too, so a dashboard sees unpairing live. RLS
-- applies to Realtime.
do $$
begin
  if exists (select 1 from pg_publication where pubname = 'supabase_realtime') then
    alter publication supabase_realtime add table public.commands, public.partnerships;
  end if;
end $$;
