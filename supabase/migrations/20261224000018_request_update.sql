-- block it. "Ask to update" on the locked screen.
--
-- * Event `update_requested`: detail = the version asked for (so `detail` may
--   now hold digits and dots). Pushes to the partners (kind 'update').
-- * Command `approve_update` {version}: lets the installer update that device
--   (never uninstall it) for 10 minutes. Signed and sensitive like the rest.

alter table public.device_events drop constraint device_events_kind_check;
alter table public.device_events add constraint device_events_kind_check check (kind in (
  'block', 'unblock_request', 'service_start', 'service_stop',
  'uninstall_started', 'uninstall_refused', 'paused', 'resumed',
  'protection_off', 'password_reset', 'struggling', 'tamper',
  'settings_changed', 'password_changed', 'remote_off', 'partner_removed', 'partner_left',
  'marked_wrong', 'update_requested'));
alter table public.device_events drop constraint device_events_detail_check;
alter table public.device_events add constraint device_events_detail_check check (
  case when kind = 'update_requested' then coalesce(detail, '') ~ '^[0-9]{1,9}\.[0-9]{1,9}\.[0-9]{1,9}$'
       else detail ~ '^[a-z_]{1,32}(,[a-z_]{1,32}){0,7}$' end);

alter table public.commands drop constraint commands_kind_check;
alter table public.commands add constraint commands_kind_check check (kind in (
  'pause', 'resume', 'approve_unblock', 'deny_unblock',
  'set_strictness', 'add_allow', 'uninstall_token', 'reset_password',
  'set_wrong_policy', 'set_allow_youtube', 'approve_update'));

create or replace function private.command_is_sensitive(p_kind text) returns boolean
language sql immutable set search_path = '' as $$
  select p_kind in ('pause', 'set_strictness', 'add_allow', 'uninstall_token',
                    'reset_password', 'approve_unblock', 'set_allow_youtube', 'approve_update')
$$;
revoke all on function private.command_is_sensitive(text) from public;

alter table private.push_outbox drop constraint push_outbox_kind_check;
alter table private.push_outbox add constraint push_outbox_kind_check
  check (kind in ('request', 'alert', 'struggling', 'summary', 'wrong', 'update'));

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
  elsif new.kind = 'update_requested' then
    insert into private.push_outbox (device_id, kind, event_kind, detail)
    values (new.device_id, 'update', new.kind, new.detail);
    perform private.push_wake();
  end if;
  return null;
end $$;
revoke all on function private.push_on_event() from public, anon, authenticated;
