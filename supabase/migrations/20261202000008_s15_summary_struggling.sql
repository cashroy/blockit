-- block it. S15: weekly partner summaries, "I'm struggling" pushes, and the
-- device's mode changing after pairing (first-run setup asks "who is this
-- PC for?" after the pairing screen).
--
-- Privacy: a summary is counts only (blocks by kind, pauses, "I'm
-- struggling" presses, streak days). Never screen content, titles or URLs.

-- ------------------------------------------------------- weekly summaries
create table public.weekly_summaries (
  id            bigint generated always as identity primary key,
  device_id     uuid not null references public.devices (id) on delete cascade,
  -- Last local day the summary covers (the 7 days up to and including it).
  week_end      date not null,
  blocks        integer not null check (blocks between 0 and 1000000),
  sites         integer not null check (sites between 0 and 1000000),
  images        integer not null check (images between 0 and 1000000),
  text_blocks   integer not null check (text_blocks between 0 and 1000000),
  pauses        integer not null check (pauses between 0 and 100000),
  struggling    integer not null check (struggling between 0 and 100000),
  streak_days   integer not null check (streak_days between 0 and 100000),
  best_days     integer not null check (best_days between 0 and 100000),
  created_at    timestamptz not null default now(),
  unique (device_id, week_end)
);
create index weekly_summaries_device_idx on public.weekly_summaries (device_id, week_end desc);

alter table public.weekly_summaries enable row level security;
revoke all on public.weekly_summaries from anon, authenticated;
grant select on public.weekly_summaries to authenticated;
-- The device's partners (and the device itself) read them; only the RPC
-- below writes.
create policy weekly_summaries_select on public.weekly_summaries for select to authenticated
  using (device_id = (select private.my_device_id()) or private.is_partner_of(device_id));

-- Device: store this week's summary (once per week_end; a repeat is a no-op).
create function public.device_weekly_summary(
  p_week_end date, p_blocks integer, p_sites integer, p_images integer, p_text integer,
  p_pauses integer, p_struggling integer, p_streak_days integer, p_best_days integer
) returns boolean
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_device uuid := private.my_device_id();
  v_id     bigint;
begin
  if v_device is null then
    raise exception 'not a device' using errcode = '42501';
  end if;
  if p_week_end > (now() at time zone 'utc')::date + 1 or p_week_end < (now() at time zone 'utc')::date - 14 then
    raise exception 'week_end out of range' using errcode = '22023';
  end if;
  insert into public.weekly_summaries (device_id, week_end, blocks, sites, images, text_blocks,
                                       pauses, struggling, streak_days, best_days)
  values (v_device, p_week_end, p_blocks, p_sites, p_images, p_text,
          p_pauses, p_struggling, p_streak_days, p_best_days)
  on conflict (device_id, week_end) do nothing
  returning id into v_id;
  if v_id is not null then
    insert into private.push_outbox (device_id, kind, detail)
    values (v_device, 'summary',
            format('blocks=%s,streak=%s,struggling=%s', p_blocks, p_streak_days, p_struggling));
    perform private.push_wake();
  end if;
  -- Keep a year of them.
  delete from public.weekly_summaries
   where device_id = v_device and week_end < (now() at time zone 'utc')::date - 400;
  return v_id is not null;
end $$;

-- -------------------------------------------------------- push outbox kinds
alter table private.push_outbox drop constraint push_outbox_kind_check;
alter table private.push_outbox add constraint push_outbox_kind_check
  check (kind in ('request', 'alert', 'struggling', 'summary'));

-- "I'm struggling" (the device only uploads it when the owner allows it):
-- a gentle push, not an alert.
create or replace function private.push_on_event() returns trigger
language plpgsql security definer set search_path = '' as $$
begin
  if private.event_is_alert(new.kind, new.detail) then
    insert into private.push_outbox (device_id, kind, event_kind, detail)
    values (new.device_id, 'alert', new.kind, new.detail);
    perform private.push_wake();
  elsif new.kind = 'struggling' then
    insert into private.push_outbox (device_id, kind, event_kind)
    values (new.device_id, 'struggling', new.kind);
    perform private.push_wake();
  end if;
  return null;
end $$;
revoke all on function private.push_on_event() from public, anon, authenticated;

-- ------------------------------------------------------------ device mode
-- Device: Self or Parent mode, chosen in first-run setup after pairing (or
-- changed later in the app). Partner roles follow: in Parent mode every
-- partner is a parent; in Self mode an accountability partner. Logged as a
-- settings change so partners see it.
create function public.device_set_mode(p_mode text) returns void
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_device uuid := private.my_device_id();
  v_old    text;
  v_role   text;
begin
  if v_device is null then
    raise exception 'not a device' using errcode = '42501';
  end if;
  if p_mode not in ('self', 'parent') then
    raise exception 'mode must be self or parent' using errcode = '22023';
  end if;
  select d.mode into v_old from public.devices d where d.id = v_device for update;
  if v_old = p_mode then
    return;
  end if;
  update public.devices set mode = p_mode where id = v_device;
  v_role := case p_mode when 'parent' then 'parent' else 'accountability' end;
  update public.partnerships set role = v_role where device_id = v_device;
  insert into public.device_events (device_id, kind, detail, occurred_at)
  values (v_device, 'settings_changed', 'mode', now());
end $$;

revoke all on function public.device_weekly_summary(date, integer, integer, integer, integer, integer, integer, integer, integer),
  public.device_set_mode(text) from public, anon;
grant execute on function public.device_weekly_summary(date, integer, integer, integer, integer, integer, integer, integer, integer),
  public.device_set_mode(text) to authenticated;
