-- block it. S14b: app lock, fresh checks for sensitive actions, signed
-- commands, Web Push, self-serve account deletion.
--
--   * step-up grants: a short window (5 min) opened by a fresh passkey
--     assertion (verified by the `auth-extra` Edge Function) or by a sign-in
--     in the last 5 minutes (JWT `amr` timestamp). Sensitive commands,
--     adding a signing key, setting the app PIN and deleting the account
--     need one, so a stolen session alone can't loosen protection.
--   * partner signing keys (Ed25519, made and kept on the phone, never
--     extractable). Every command is signed on the phone; the device gets
--     the keys of its partners with its pending commands and rejects
--     anything unsigned (blockit-cloud `command::decide`).
--   * app PIN (6 digits) for the app lock: only a PBKDF2 hash, checked by
--     the Edge Function; 5 wrong tries delete it (sign in again).
--   * Web Push: partners' push subscriptions + an outbox filled by triggers
--     (unblock requests, tamper and other alert events); the Edge Function
--     `push-send` drains it. It holds no secrets: calling it only sends what
--     is already queued.
--   * partner_left events, so a partner leaving (or deleting their account)
--     is visible to the device's other partners.

-- ------------------------------------------------------------ step-up
create table private.stepup_grants (
  user_id    uuid primary key references auth.users (id) on delete cascade,
  method     text not null check (method in ('passkey', 'signin')),
  expires_at timestamptz not null
);

create function private.has_stepup() returns boolean
language sql stable security definer set search_path = '' as $$
  select exists (select 1 from private.stepup_grants g
                  where g.user_id = (select auth.uid()) and g.expires_at > now())
$$;
revoke all on function private.has_stepup() from public;

-- When the current window closes (NULL: none open). For the dashboard.
create function public.stepup_until()
returns timestamptz
language sql stable security definer set search_path = '' as $$
  select g.expires_at from private.stepup_grants g
   where g.user_id = (select auth.uid()) and g.expires_at > now()
$$;

-- A sign-in (password, Google, email link, passkey session) in the last 5
-- minutes counts as a fresh check. The JWT's `amr` lists each sign-in
-- method with the time it happened; refreshing a token doesn't change it.
create function public.stepup_from_signin()
returns timestamptz
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_uid uuid := auth.uid();
  v_at  bigint;
  v_exp timestamptz;
begin
  if not private.is_partner_account() then
    raise exception 'only a partner account' using errcode = '42501';
  end if;
  select max((a ->> 'timestamp')::bigint) into v_at
    from jsonb_array_elements(coalesce(auth.jwt() -> 'amr', '[]'::jsonb)) a
   where jsonb_typeof(a) = 'object' and (a ->> 'timestamp') ~ '^[0-9]{1,12}$';
  if v_at is null or to_timestamp(v_at) < now() - interval '5 minutes' then
    return null;
  end if;
  v_exp := least(to_timestamp(v_at) + interval '5 minutes', now() + interval '5 minutes');
  insert into private.stepup_grants (user_id, method, expires_at) values (v_uid, 'signin', v_exp)
  on conflict (user_id) do update set method = excluded.method,
    expires_at = greatest(private.stepup_grants.expires_at, excluded.expires_at);
  return v_exp;
end $$;

create function public.svc_stepup_grant(p_user uuid, p_method text)
returns timestamptz
language plpgsql volatile security definer set search_path = '' as $$
declare v_exp timestamptz := now() + interval '5 minutes';
begin
  if not private.user_is_partner(p_user) then
    raise exception 'only a partner account' using errcode = '42501';
  end if;
  insert into private.stepup_grants (user_id, method, expires_at) values (p_user, p_method, v_exp)
  on conflict (user_id) do update set method = excluded.method, expires_at = excluded.expires_at;
  return v_exp;
end $$;

create function public.svc_stepup_valid(p_user uuid)
returns boolean
language sql stable security definer set search_path = '' as $$
  select exists (select 1 from private.stepup_grants g where g.user_id = p_user and g.expires_at > now())
$$;

-- Passkeys of one account (for a step-up assertion: only these may answer).
-- svc_passkey_ids (S14) already returns them.

-- ------------------------------------------------------- signing keys
create table public.partner_keys (
  id           uuid primary key default gen_random_uuid(),
  user_id      uuid not null references auth.users (id) on delete cascade,
  -- Raw 32-byte Ed25519 public key, standard base64 (as blockit-cloud reads it).
  public_key   text not null unique check (public_key ~ '^[A-Za-z0-9+/]{43}=$'),
  name         text not null check (char_length(btrim(name)) between 1 and 40),
  created_at   timestamptz not null default now(),
  last_used_at timestamptz
);
create index partner_keys_user_idx on public.partner_keys (user_id);

alter table public.partner_keys enable row level security;
revoke all on public.partner_keys from anon, authenticated;
grant select (id, user_id, public_key, name, created_at, last_used_at) on public.partner_keys to authenticated;
grant delete on public.partner_keys to authenticated;
create policy partner_keys_select_own on public.partner_keys for select to authenticated
  using (user_id = (select auth.uid()));
create policy partner_keys_delete_own on public.partner_keys for delete to authenticated
  using (user_id = (select auth.uid()));

-- Partner: register this phone's signing key. Needs a fresh check, so a
-- stolen session can't add its own key and then sign commands.
create function public.add_signing_key(p_public_key text, p_name text)
returns uuid
language plpgsql volatile security definer set search_path = '' as $$
declare v_id uuid;
begin
  if not private.is_partner_account() then
    raise exception 'only a partner account' using errcode = '42501';
  end if;
  if not private.has_stepup() then
    raise exception 'confirm it''s you first' using errcode = '42501', hint = 'stepup';
  end if;
  if (select count(*) from public.partner_keys where user_id = (select auth.uid())) >= 10 then
    raise exception 'this account already has 10 phones that can send commands; remove one in Account'
      using errcode = '54000';
  end if;
  insert into public.partner_keys (user_id, public_key, name)
  values ((select auth.uid()), p_public_key, coalesce(nullif(btrim(left(p_name, 40)), ''), 'Phone'))
  returning id into v_id;
  return v_id;
end $$;

-- ------------------------------------------------------ signed commands
-- nonce: chosen by the phone and covered by the signature (seq is only
-- known after the insert). Unique per device, so a signed command can't be
-- queued twice; the device also remembers the nonces it applied.
alter table public.commands add column nonce uuid;
create unique index commands_device_nonce_idx on public.commands (device_id, nonce);
alter table public.commands add constraint commands_signature_format
  check (signature is null or signature ~ '^[A-Za-z0-9+/]{86}==$');

-- What loosens protection needs a fresh check (passkey or a new sign-in).
create function private.command_is_sensitive(p_kind text) returns boolean
language sql immutable set search_path = '' as $$
  select p_kind in ('pause', 'set_strictness', 'add_allow', 'uninstall_token',
                    'reset_password', 'approve_unblock')
$$;
revoke all on function private.command_is_sensitive(text) from public;

drop function public.decide_unblock_request(uuid, boolean, integer);
drop function public.issue_command(uuid, text, jsonb, integer);

create function private.issue_signed(
  p_device uuid, p_kind text, p_payload jsonb, p_expires_ms bigint, p_nonce uuid, p_signature text
) returns public.commands
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_uid uuid := auth.uid();
  v_seq bigint;
  v_row public.commands;
  v_payload jsonb := coalesce(p_payload, '{}'::jsonb);
  v_exp timestamptz;
begin
  if v_uid is null or private.is_anonymous() or not private.is_partner_of(p_device) then
    raise exception 'not a partner of this device' using errcode = '42501';
  end if;
  if p_nonce is null or p_signature is null or p_signature !~ '^[A-Za-z0-9+/]{86}==$' then
    raise exception 'commands must be signed on your phone' using errcode = '22023';
  end if;
  if not exists (select 1 from public.partner_keys k where k.user_id = v_uid) then
    raise exception 'this phone can''t send commands yet; confirm it''s you first' using errcode = '42501', hint = 'stepup';
  end if;
  if private.command_is_sensitive(p_kind) and not private.has_stepup() then
    raise exception 'confirm it''s you first' using errcode = '42501', hint = 'stepup';
  end if;
  v_exp := to_timestamp(p_expires_ms / 1000.0);
  if p_expires_ms is null or v_exp < now() + interval '10 seconds' or v_exp > now() + interval '7 days' then
    raise exception 'expiry must be 10 s .. 7 days from now (check the phone''s clock)' using errcode = '22023';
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

  perform 1 from public.devices where id = p_device for update;
  select coalesce(max(c.seq), 0) + 1 into v_seq from public.commands c where c.device_id = p_device;

  insert into public.commands (device_id, seq, kind, payload, issued_by, created_at, expires_at, nonce, signature)
  values (p_device, v_seq, p_kind, v_payload, v_uid, now(), v_exp, p_nonce, p_signature)
  returning * into v_row;
  return v_row;
end $$;
revoke all on function private.issue_signed(uuid, text, jsonb, bigint, uuid, text) from public;

-- Partner: queue a signed command. The phone signs
--   "blockit-command-v2\n<device>\n<nonce>\n<kind>\n<payload>\n<expires_ms>"
-- (payload = compact JSON, keys sorted), see blockit-cloud keys.rs.
create function public.issue_command(
  p_device uuid, p_kind text, p_payload jsonb, p_expires_ms bigint, p_nonce uuid, p_signature text
) returns public.commands
language plpgsql volatile security definer set search_path = '' as $$
begin
  if p_kind in ('approve_unblock', 'deny_unblock') then
    raise exception 'use decide_unblock_request' using errcode = '22023';
  end if;
  return private.issue_signed(p_device, p_kind, p_payload, p_expires_ms, p_nonce, p_signature);
end $$;

-- Partner: approve or deny an unblock request. The phone signs the command
-- with payload {"minutes": m, "request_id": "<id>"}.
create function public.decide_unblock_request(
  p_id uuid, p_approve boolean, p_minutes integer, p_expires_ms bigint, p_nonce uuid, p_signature text
) returns void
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
  perform private.issue_signed(
    v_req.device_id,
    case when p_approve then 'approve_unblock' else 'deny_unblock' end,
    jsonb_build_object('request_id', p_id, 'minutes', p_minutes),
    p_expires_ms, p_nonce, p_signature);
  update public.unblock_requests
     set status = case when p_approve then 'approved' else 'denied' end,
         decided_by = auth.uid(), decided_at = now()
   where id = p_id;
end $$;

revoke all on function public.issue_command(uuid, text, jsonb, bigint, uuid, text),
  public.decide_unblock_request(uuid, boolean, integer, bigint, uuid, text),
  public.add_signing_key(text, text), public.stepup_until(), public.stepup_from_signin()
  from public, anon;
grant execute on function public.issue_command(uuid, text, jsonb, bigint, uuid, text),
  public.decide_unblock_request(uuid, boolean, integer, bigint, uuid, text),
  public.add_signing_key(text, text), public.stepup_until(), public.stepup_from_signin()
  to authenticated;

-- Device: pending commands (now with the nonce) plus the signing keys of
-- its partners, so it can check every signature.
create or replace function public.device_pending_commands()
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
               'issued_by', c.issued_by, 'signature', c.signature, 'nonce', c.nonce,
               'expires_at_ms', (extract(epoch from c.expires_at) * 1000)::bigint)
             order by c.seq)
        from (select * from public.commands
               where device_id = v_device and status = 'pending'
               order by seq limit 50) c), '[]'::jsonb),
    'keys', coalesce((
      select jsonb_object_agg(x.user_id, x.keys)
        from (select k.user_id, jsonb_agg(k.public_key order by k.created_at) as keys
                from public.partner_keys k
                join public.partnerships p on p.partner_id = k.user_id and p.device_id = v_device
               group by k.user_id) x), '{}'::jsonb));
end $$;

-- ---------------------------------------------------------------- PIN
create table private.app_pins (
  user_id    uuid primary key references auth.users (id) on delete cascade,
  -- PBKDF2-SHA256, base64url hash + salt; iterations stored so they can rise.
  hash       text not null check (hash ~ '^[A-Za-z0-9_-]{43}$'),
  salt       text not null check (salt ~ '^[A-Za-z0-9_-]{22}$'),
  iterations integer not null check (iterations between 100000 and 10000000),
  failures   integer not null default 0,
  updated_at timestamptz not null default now()
);

create function public.has_app_pin()
returns boolean
language sql stable security definer set search_path = '' as $$
  select exists (select 1 from private.app_pins p where p.user_id = (select auth.uid()))
$$;

-- Partner: remove their own PIN (the lock then uses passkeys only, or is off).
create function public.clear_app_pin()
returns void
language sql volatile security definer set search_path = '' as $$
  delete from private.app_pins where user_id = (select auth.uid())
$$;

create function public.svc_pin_get(p_user uuid)
returns table (hash text, salt text, iterations integer, failures integer)
language sql stable security definer set search_path = '' as $$
  select p.hash, p.salt, p.iterations, p.failures from private.app_pins p where p.user_id = p_user
$$;

create function public.svc_pin_set(p_user uuid, p_hash text, p_salt text, p_iterations integer)
returns void
language plpgsql volatile security definer set search_path = '' as $$
begin
  if not private.user_is_partner(p_user) then
    raise exception 'only a partner account' using errcode = '42501';
  end if;
  insert into private.app_pins (user_id, hash, salt, iterations) values (p_user, p_hash, p_salt, p_iterations)
  on conflict (user_id) do update set hash = excluded.hash, salt = excluded.salt,
    iterations = excluded.iterations, failures = 0, updated_at = now();
end $$;

-- A wrong PIN: returns tries left; at 0 the PIN is deleted.
create function public.svc_pin_failed(p_user uuid)
returns integer
language plpgsql volatile security definer set search_path = '' as $$
declare v_fail integer;
begin
  update private.app_pins set failures = failures + 1 where user_id = p_user returning failures into v_fail;
  if v_fail is null then return 0; end if;
  if v_fail >= 5 then
    delete from private.app_pins where user_id = p_user;
    return 0;
  end if;
  return 5 - v_fail;
end $$;

create function public.svc_pin_ok(p_user uuid)
returns void
language sql volatile security definer set search_path = '' as $$
  update private.app_pins set failures = 0 where user_id = p_user
$$;

revoke all on function public.has_app_pin(), public.clear_app_pin() from public, anon;
grant execute on function public.has_app_pin(), public.clear_app_pin() to authenticated;

-- -------------------------------------------------------------- push
create table public.push_subscriptions (
  id         uuid primary key default gen_random_uuid(),
  user_id    uuid not null references auth.users (id) on delete cascade default auth.uid(),
  endpoint   text not null unique check (endpoint ~ '^https://[^\s]+$' and char_length(endpoint) <= 1000),
  -- Browser keys (base64url): P-256 public key and 16-byte auth secret.
  p256dh     text not null check (p256dh ~ '^[A-Za-z0-9_-]{86,88}$'),
  auth       text not null check (auth ~ '^[A-Za-z0-9_-]{22,24}$'),
  created_at timestamptz not null default now()
);
create index push_subscriptions_user_idx on public.push_subscriptions (user_id);

alter table public.push_subscriptions enable row level security;
revoke all on public.push_subscriptions from anon, authenticated;
grant select (id, endpoint, created_at), delete on public.push_subscriptions to authenticated;
grant insert (endpoint, p256dh, auth) on public.push_subscriptions to authenticated;
create policy push_subscriptions_select_own on public.push_subscriptions for select to authenticated
  using (user_id = (select auth.uid()));
-- At most 10 per account (counted outside RLS: a policy can't query its own table).
create function private.can_add_push() returns boolean
language sql stable security definer set search_path = '' as $$
  select private.is_partner_account()
     and (select count(*) from public.push_subscriptions s where s.user_id = (select auth.uid())) < 10
$$;
revoke all on function private.can_add_push() from public;
grant execute on function private.can_add_push() to authenticated;
create policy push_subscriptions_insert_own on public.push_subscriptions for insert to authenticated
  with check (user_id = (select auth.uid()) and private.can_add_push());
create policy push_subscriptions_delete_own on public.push_subscriptions for delete to authenticated
  using (user_id = (select auth.uid()));

-- What to tell partners. kind: 'request' (unblock request) or 'alert'
-- (an alert event); the text is made by push-send from these words only.
create table private.push_outbox (
  id         bigint generated always as identity primary key,
  device_id  uuid not null references public.devices (id) on delete cascade,
  kind       text not null check (kind in ('request', 'alert')),
  event_kind text check (char_length(event_kind) <= 32),
  detail     text check (char_length(detail) <= 300),
  created_at timestamptz not null default now(),
  sent_at    timestamptz
);
create index push_outbox_unsent_idx on private.push_outbox (id) where sent_at is null;

-- Settings the database needs (not secrets): push_send_url.
create table private.app_settings (
  key   text primary key,
  value text not null
);
insert into private.app_settings (key, value)
values ('push_send_url', 'https://xpjfgvqxryvtzpinhrbs.supabase.co/functions/v1/push-send');

-- Wake push-send (pg_net, async: never slows the insert). No-op where pg_net
-- isn't installed (the PGlite tests); the cron below catches up.
create function private.push_wake() returns void
language plpgsql volatile security definer set search_path = '' as $$
declare v_url text;
begin
  select value into v_url from private.app_settings where key = 'push_send_url';
  if v_url is null or to_regprocedure('net.http_post(text,jsonb,jsonb,jsonb,integer)') is null then
    return;
  end if;
  execute 'select net.http_post(url := $1, body := ''{}''::jsonb, headers := ''{"content-type":"application/json"}''::jsonb, timeout_milliseconds := 5000)'
    using v_url;
exception when others then
  -- Never let a push problem block an event upload.
  null;
end $$;
revoke all on function private.push_wake() from public;

-- Events that are alerts (same as the dashboard's red lines).
create function private.event_is_alert(p_kind text, p_detail text) returns boolean
language sql immutable set search_path = '' as $$
  select p_kind in ('tamper', 'uninstall_started', 'uninstall_refused', 'protection_off',
                    'remote_off', 'partner_removed', 'partner_left')
      or (p_kind = 'service_stop' and coalesce(p_detail, '') !~ '(^|,)(shutdown|sleep)(,|$)')
$$;
revoke all on function private.event_is_alert(text, text) from public;

create function private.push_on_event() returns trigger
language plpgsql security definer set search_path = '' as $$
begin
  if private.event_is_alert(new.kind, new.detail) then
    insert into private.push_outbox (device_id, kind, event_kind, detail)
    values (new.device_id, 'alert', new.kind, new.detail);
    perform private.push_wake();
  end if;
  return null;
end $$;
create trigger device_events_push after insert on public.device_events
  for each row execute function private.push_on_event();

create function private.push_on_request() returns trigger
language plpgsql security definer set search_path = '' as $$
begin
  insert into private.push_outbox (device_id, kind) values (new.device_id, 'request');
  perform private.push_wake();
  return null;
end $$;
create trigger unblock_requests_push after insert on public.unblock_requests
  for each row execute function private.push_on_request();

-- push-send: take up to 50 unsent rows (marked sent at once, so two runs
-- never double-send) with every subscription of the device's partners.
create function public.svc_push_take()
returns table (outbox_id bigint, device_id uuid, device_name text, mode text, kind text,
               event_kind text, detail text, sub_id uuid, endpoint text, p256dh text, auth text)
language plpgsql volatile security definer set search_path = '' as $$
begin
  delete from private.push_outbox where created_at < now() - interval '2 days';
  return query
    with taken as (
      update private.push_outbox o set sent_at = now()
       where o.id in (select x.id from private.push_outbox x where x.sent_at is null
                        and x.created_at > now() - interval '1 day'
                      order by x.id limit 50 for update skip locked)
      returning o.id, o.device_id, o.kind, o.event_kind, o.detail
    )
    select t.id, t.device_id, d.name, d.mode, t.kind, t.event_kind, t.detail,
           s.id, s.endpoint, s.p256dh, s.auth
      from taken t
      join public.devices d on d.id = t.device_id
      join public.partnerships p on p.device_id = t.device_id
      join public.push_subscriptions s on s.user_id = p.partner_id
     order by t.id;
end $$;

-- A subscription the push service says is gone (404/410).
create function public.svc_push_gone(p_sub uuid)
returns void
language sql volatile security definer set search_path = '' as $$
  delete from public.push_subscriptions where id = p_sub
$$;

-- Safety net: wake push-send every minute while something is waiting.
do $$
begin
  if exists (select 1 from pg_available_extensions where name = 'pg_net') then
    create extension if not exists pg_net;
  end if;
  if exists (select 1 from pg_extension where extname = 'pg_cron') then
    perform cron.schedule('blockit-push-catchup', '* * * * *',
      'select private.push_wake() where exists (select 1 from private.push_outbox where sent_at is null and created_at > now() - interval ''1 day'')');
  end if;
end $$;

-- ------------------------------------------------- partner_left events
alter table public.device_events drop constraint device_events_kind_check;
alter table public.device_events add constraint device_events_kind_check check (kind in (
  'block', 'unblock_request', 'service_start', 'service_stop',
  'uninstall_started', 'uninstall_refused', 'paused', 'resumed',
  'protection_off', 'password_reset', 'struggling', 'tamper',
  'settings_changed', 'password_changed', 'remote_off', 'partner_removed', 'partner_left'));

-- A partner leaving (or deleting their account) is seen by the others.
-- Not when the device removed them (that is `partner_removed`) or the
-- device itself is being deleted.
create function private.partnership_gone() returns trigger
language plpgsql security definer set search_path = '' as $$
begin
  if private.my_device_id() is distinct from old.device_id
     and exists (select 1 from public.devices d where d.id = old.device_id) then
    insert into public.device_events (device_id, kind, occurred_at) values (old.device_id, 'partner_left', now());
  end if;
  return null;
end $$;
create trigger partnerships_gone after delete on public.partnerships
  for each row execute function private.partnership_gone();

-- ------------------------------------------------------------- grants
revoke all on function private.push_on_event(), private.push_on_request(), private.partnership_gone()
  from public, anon, authenticated;
revoke all on function
  public.svc_stepup_grant(uuid, text), public.svc_stepup_valid(uuid),
  public.svc_pin_get(uuid), public.svc_pin_set(uuid, text, text, integer),
  public.svc_pin_failed(uuid), public.svc_pin_ok(uuid),
  public.svc_push_take(), public.svc_push_gone(uuid)
  from public, anon, authenticated;
grant execute on function
  public.svc_stepup_grant(uuid, text), public.svc_stepup_valid(uuid),
  public.svc_pin_get(uuid), public.svc_pin_set(uuid, text, text, integer),
  public.svc_pin_failed(uuid), public.svc_pin_ok(uuid),
  public.svc_push_take(), public.svc_push_gone(uuid)
  to service_role;
