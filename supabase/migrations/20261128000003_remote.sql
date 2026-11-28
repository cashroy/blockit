-- block it. S12: tables S13 needs for remote commands, heartbeats, tamper
-- alerts and unblock requests. S13 adds delivery (Realtime/poll), command
-- signatures and the tamper cron; this file fixes the shape and the rules.

-- -------------------------------------------------------------- commands
-- Written only through issue_command(); the device reads its own and acks
-- through ack_command(). `seq` rises by one per device; the device keeps
-- the highest applied seq (config `remote.last_command_seq`) for replay
-- protection, and ignores anything expired.
create table public.commands (
  id         uuid primary key default gen_random_uuid(),
  device_id  uuid not null references public.devices (id) on delete cascade,
  seq        bigint not null check (seq >= 1),
  kind       text not null check (kind in (
               'pause', 'resume', 'approve_unblock', 'deny_unblock',
               'set_strictness', 'add_allow', 'uninstall_token', 'reset_password')),
  payload    jsonb not null default '{}'::jsonb
             check (jsonb_typeof(payload) = 'object' and pg_column_size(payload) <= 2048),
  issued_by  uuid references auth.users (id) on delete set null,
  created_at timestamptz not null default now(),
  expires_at timestamptz not null,
  -- S13: Ed25519/WebAuthn signature over (device_id, seq, kind, payload, expires_at).
  signature  text check (char_length(signature) <= 1024),
  status     text not null default 'pending' check (status in ('pending', 'applied', 'rejected')),
  acked_at   timestamptz,
  result     text check (char_length(result) <= 200),
  unique (device_id, seq),
  check (expires_at > created_at and expires_at <= created_at + interval '7 days')
);

-- ----------------------------------------------------------- device events
-- Append-only log from the device: heartbeats-adjacent facts and counts for
-- partners and tamper alerts. Columns are limited to what may leave the
-- device: kind, category, app name, optional domain, count, timestamp.
-- The device can't edit or delete them (tamper evidence).
create table public.device_events (
  id          bigint generated always as identity primary key,
  device_id   uuid not null references public.devices (id) on delete cascade,
  kind        text not null check (kind in (
                'block', 'unblock_request', 'service_start', 'service_stop',
                'uninstall_started', 'uninstall_refused', 'paused', 'resumed',
                'protection_off', 'password_reset', 'struggling', 'tamper')),
  category    text check (category in ('explicit_image', 'explicit_text', 'adult_domain', 'suggestive')),
  app_name    text check (char_length(app_name) <= 128 and app_name !~ '[\\/]'),
  domain      text check (char_length(domain) <= 253 and domain ~ '^[a-z0-9.-]+$'),
  count       integer not null default 1 check (count between 1 and 100000),
  occurred_at timestamptz not null,
  received_at timestamptz not null default now(),
  check (occurred_at <= received_at + interval '5 minutes')
);
create index device_events_device_idx on public.device_events (device_id, occurred_at desc);

-- -------------------------------------------------------- unblock requests
create table public.unblock_requests (
  id          uuid primary key default gen_random_uuid(),
  device_id   uuid not null references public.devices (id) on delete cascade,
  app_name    text not null check (char_length(app_name) between 1 and 128 and app_name !~ '[\\/]'),
  domain      text check (char_length(domain) <= 253 and domain ~ '^[a-z0-9.-]+$'),
  category    text check (category in ('explicit_image', 'explicit_text', 'adult_domain', 'suggestive')),
  created_at  timestamptz not null default now(),
  status      text not null default 'pending' check (status in ('pending', 'approved', 'denied')),
  decided_by  uuid references auth.users (id) on delete set null,
  decided_at  timestamptz
);
create index unblock_requests_device_idx on public.unblock_requests (device_id, created_at desc);

-- --------------------------------------------------------------------- RLS
alter table public.commands         enable row level security;
alter table public.device_events    enable row level security;
alter table public.unblock_requests enable row level security;

revoke all on public.commands, public.device_events, public.unblock_requests from anon, authenticated;

-- commands: device reads its own; a partner reads the ones they issued.
grant select on public.commands to authenticated;
create policy commands_select on public.commands for select to authenticated
  using (device_id = (select private.my_device_id()) or issued_by = (select auth.uid()));

-- device_events: device inserts for itself only; all its partners read.
grant select on public.device_events to authenticated;
grant insert (device_id, kind, category, app_name, domain, count, occurred_at)
  on public.device_events to authenticated;
create policy device_events_select on public.device_events for select to authenticated
  using (device_id = (select private.my_device_id()) or private.is_partner_of(device_id));
create policy device_events_insert on public.device_events for insert to authenticated
  with check (device_id = (select private.my_device_id()));

-- unblock_requests: device creates (always pending) and reads its own;
-- partners read and decide through decide_unblock_request().
grant select on public.unblock_requests to authenticated;
grant insert (device_id, app_name, domain, category) on public.unblock_requests to authenticated;
create policy unblock_requests_select on public.unblock_requests for select to authenticated
  using (device_id = (select private.my_device_id()) or private.is_partner_of(device_id));
create policy unblock_requests_insert on public.unblock_requests for insert to authenticated
  with check (device_id = (select private.my_device_id()));

-- ------------------------------------------------------------------- RPCs

-- Device: heartbeat. S13 calls it every `remote.heartbeat_secs` (5 min); the
-- tamper cron flags devices whose last_seen_at goes stale.
create function public.device_heartbeat(p_app_version text default null)
returns timestamptz
language plpgsql volatile security definer set search_path = '' as $$
declare v_device uuid := private.my_device_id(); v_now timestamptz := now();
begin
  if v_device is null then
    raise exception 'not a device' using errcode = '42501';
  end if;
  update public.devices
     set last_seen_at = v_now, app_version = coalesce(p_app_version, app_version)
   where id = v_device;
  return v_now;
end $$;

-- Partner: queue a command for a paired device. Secrets never travel in
-- plain text: an uninstall token or a reset password is generated on the
-- partner's phone and only its Argon2id hash is sent (the device stores it
-- as `remote.uninstall_token`).
create function public.issue_command(
  p_device uuid, p_kind text, p_payload jsonb default '{}'::jsonb, p_ttl_secs integer default 600
) returns public.commands
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_uid uuid := auth.uid();
  v_seq bigint;
  v_row public.commands;
  v_payload jsonb := coalesce(p_payload, '{}'::jsonb);
begin
  if v_uid is null or private.is_anonymous() or not private.is_partner_of(p_device) then
    raise exception 'not a partner of this device' using errcode = '42501';
  end if;
  if p_ttl_secs is null or p_ttl_secs < 30 or p_ttl_secs > 7 * 86400 then
    raise exception 'ttl must be 30 s .. 7 days' using errcode = '22023';
  end if;
  if jsonb_typeof(v_payload) <> 'object' then
    raise exception 'payload must be an object' using errcode = '22023';
  end if;
  if p_kind in ('uninstall_token', 'reset_password') then
    if (select count(*) from jsonb_object_keys(v_payload) k
        where k not in ('hash', 'expires_at_ms')) > 0
       or coalesce(v_payload ->> 'hash', '') not like '$argon2id$%' then
      raise exception '% payload must be {hash: argon2id, expires_at_ms}; never the secret itself', p_kind
        using errcode = '22023';
    end if;
  end if;

  -- Serialise seq per device.
  perform 1 from public.devices where id = p_device for update;
  select coalesce(max(c.seq), 0) + 1 into v_seq from public.commands c where c.device_id = p_device;

  insert into public.commands (device_id, seq, kind, payload, issued_by, expires_at)
  values (p_device, v_seq, p_kind, v_payload, v_uid, now() + make_interval(secs => p_ttl_secs))
  returning * into v_row;
  return v_row;
end $$;

-- Device: report the outcome of one of its own pending commands.
create function public.ack_command(p_id uuid, p_status text, p_result text default null)
returns void
language plpgsql volatile security definer set search_path = '' as $$
declare v_device uuid := private.my_device_id();
begin
  if v_device is null then
    raise exception 'not a device' using errcode = '42501';
  end if;
  if p_status not in ('applied', 'rejected') then
    raise exception 'status must be applied or rejected' using errcode = '22023';
  end if;
  update public.commands
     set status = p_status, acked_at = now(), result = left(p_result, 200)
   where id = p_id and device_id = v_device and status = 'pending';
  if not found then
    raise exception 'no such pending command' using errcode = 'P0002';
  end if;
end $$;

-- Partner: approve or deny an unblock request. Approving also queues an
-- approve_unblock command (S13 applies it as a temporary allow).
create function public.decide_unblock_request(p_id uuid, p_approve boolean, p_minutes integer default 15)
returns void
language plpgsql volatile security definer set search_path = '' as $$
declare v_req public.unblock_requests;
begin
  select * into v_req from public.unblock_requests where id = p_id for update;
  if not found or private.is_anonymous() or not private.is_partner_of(v_req.device_id) then
    raise exception 'no such request' using errcode = 'P0002';
  end if;
  if v_req.status <> 'pending' then
    raise exception 'already decided' using errcode = '22023';
  end if;
  if p_minutes is null or p_minutes < 1 or p_minutes > 240 then
    raise exception 'minutes must be 1..240' using errcode = '22023';
  end if;
  update public.unblock_requests
     set status = case when p_approve then 'approved' else 'denied' end,
         decided_by = auth.uid(), decided_at = now()
   where id = p_id;
  perform public.issue_command(
    v_req.device_id,
    case when p_approve then 'approve_unblock' else 'deny_unblock' end,
    jsonb_build_object('request_id', p_id, 'minutes', p_minutes));
end $$;

revoke all on function public.device_heartbeat(text), public.issue_command(uuid, text, jsonb, integer),
  public.ack_command(uuid, text, text), public.decide_unblock_request(uuid, boolean, integer)
  from public, anon;
grant execute on function public.device_heartbeat(text), public.issue_command(uuid, text, jsonb, integer),
  public.ack_command(uuid, text, text), public.decide_unblock_request(uuid, boolean, integer)
  to authenticated;
