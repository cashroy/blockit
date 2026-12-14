-- block it. S17c: "This is wrong" can't be a quiet escape hatch.
--
-- * Event `marked_wrong`: the device used "This is wrong" (after its wait).
--   app_name = the app, detail = 'tell' (the partner is told) or 'ask'
--   (the partner was asked: the unblock request pushes, this only counts),
--   count = which use today on the PC's own day (1, 2, 3...).
-- * Push kind 'wrong': "marked a block wrong in <app>, 2nd today"; two or
--   more in 10 minutes make it a stronger push.
-- * Command `set_wrong_policy` {wait_secs 5..120, daily_limit 0..10, ask}:
--   the partner picks "Tell me" or "Ask me" (signed on the phone like the
--   rest; not sensitive: both choices are stricter or equal).
-- * Weekly summary: how many times it was used.
--
-- Privacy: counts, app names and times only. Never screen content.

-- --------------------------------------------------------------- events
alter table public.device_events drop constraint device_events_kind_check;
alter table public.device_events add constraint device_events_kind_check check (kind in (
  'block', 'unblock_request', 'service_start', 'service_stop',
  'uninstall_started', 'uninstall_refused', 'paused', 'resumed',
  'protection_off', 'password_reset', 'struggling', 'tamper',
  'settings_changed', 'password_changed', 'remote_off', 'partner_removed', 'partner_left',
  'marked_wrong'));

-- --------------------------------------------------------------- commands
alter table public.commands drop constraint if exists commands_kind_check;
alter table public.commands add constraint commands_kind_check check (kind in (
  'pause', 'resume', 'approve_unblock', 'deny_unblock',
  'set_strictness', 'add_allow', 'uninstall_token', 'reset_password',
  'set_wrong_policy'));

-- ------------------------------------------------------------ push outbox
alter table private.push_outbox drop constraint push_outbox_kind_check;
alter table private.push_outbox add constraint push_outbox_kind_check
  check (kind in ('request', 'alert', 'struggling', 'summary', 'wrong'));

create or replace function private.push_on_event() returns trigger
language plpgsql security definer set search_path = '' as $$
declare v_recent integer;
begin
  if private.event_is_alert(new.kind, new.detail) then
    insert into private.push_outbox (device_id, kind, event_kind, detail)
    values (new.device_id, 'alert', new.kind, new.detail);
    perform private.push_wake();
  elsif new.kind = 'struggling' then
    insert into private.push_outbox (device_id, kind, event_kind)
    values (new.device_id, 'struggling', new.kind);
    perform private.push_wake();
  elsif new.kind = 'marked_wrong' and coalesce(new.detail, '') <> 'ask' then
    -- This one included (the trigger runs after the insert).
    select count(*) into v_recent from public.device_events e
     where e.device_id = new.device_id and e.kind = 'marked_wrong'
       and e.occurred_at > new.occurred_at - interval '10 minutes'
       and e.occurred_at <= new.occurred_at;
    -- "<nth>,<one|burst>,<app>" (the app last: it may hold commas).
    insert into private.push_outbox (device_id, kind, event_kind, detail)
    values (new.device_id, 'wrong', new.kind,
            left(format('%s,%s,%s', least(new.count, 99),
                        case when v_recent >= 2 then 'burst' else 'one' end,
                        coalesce(new.app_name, '')), 300));
    perform private.push_wake();
  end if;
  return null;
end $$;
revoke all on function private.push_on_event() from public, anon, authenticated;

-- ------------------------------------------------------- weekly summaries
alter table public.weekly_summaries
  add column wrong integer not null default 0 check (wrong between 0 and 100000);

drop function public.device_weekly_summary(date, integer, integer, integer, integer, integer, integer, integer, integer);
-- p_wrong has a default: devices before S17c send nine arguments.
create function public.device_weekly_summary(
  p_week_end date, p_blocks integer, p_sites integer, p_images integer, p_text integer,
  p_pauses integer, p_struggling integer, p_streak_days integer, p_best_days integer,
  p_wrong integer default 0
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
                                       pauses, struggling, streak_days, best_days, wrong)
  values (v_device, p_week_end, p_blocks, p_sites, p_images, p_text,
          p_pauses, p_struggling, p_streak_days, p_best_days, coalesce(p_wrong, 0))
  on conflict (device_id, week_end) do nothing
  returning id into v_id;
  if v_id is not null then
    insert into private.push_outbox (device_id, kind, detail)
    values (v_device, 'summary',
            format('blocks=%s,streak=%s,struggling=%s,wrong=%s',
                   p_blocks, p_streak_days, p_struggling, coalesce(p_wrong, 0)));
    perform private.push_wake();
  end if;
  delete from public.weekly_summaries
   where device_id = v_device and week_end < (now() at time zone 'utc')::date - 400;
  return v_id is not null;
end $$;
revoke all on function public.device_weekly_summary(date, integer, integer, integer, integer, integer, integer, integer, integer, integer)
  from public, anon;
grant execute on function public.device_weekly_summary(date, integer, integer, integer, integer, integer, integer, integer, integer, integer)
  to authenticated;
