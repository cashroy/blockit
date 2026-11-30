-- block it. S14: partner account extras for the website.
--
-- Partners stay normal Supabase email + password users (auth.users), so all
-- S12/S13 RLS on auth.uid() is unchanged. This adds:
--   * passkeys (WebAuthn): optional quick sign-in, several per account. The
--     Edge Function `auth-extra` verifies them and issues a normal session.
--   * a one-time recovery code (only its SHA-256 stored), a backup to the
--     "forgot password" email.
--   * failure counting + lockout for passkey and recovery-code attempts.
--
-- Only the Edge Function (service_role) may write passkeys, take challenges
-- or check recovery codes: those `svc_*` functions are granted to
-- service_role alone. Partners can list, rename and remove their own
-- passkeys through RLS.

-- ---------------------------------------------------------------- passkeys
create table public.passkeys (
  id            uuid primary key default gen_random_uuid(),
  user_id       uuid not null references auth.users (id) on delete cascade,
  -- base64url credential id and COSE public key, as @simplewebauthn gives them.
  credential_id text not null unique check (credential_id ~ '^[A-Za-z0-9_-]+$' and char_length(credential_id) between 16 and 1366),
  public_key    text not null check (public_key ~ '^[A-Za-z0-9_-]+$' and char_length(public_key) between 16 and 1366),
  counter       bigint not null default 0 check (counter >= 0),
  transports    text[] not null default '{}'
                check (cardinality(transports) <= 8),
  -- "iPhone", "Windows Hello", ... set by the partner.
  name          text not null check (char_length(btrim(name)) between 1 and 40),
  created_at    timestamptz not null default now(),
  last_used_at  timestamptz
);
create index passkeys_user_idx on public.passkeys (user_id);

alter table public.passkeys enable row level security;
revoke all on public.passkeys from anon, authenticated;
-- Partners read (public key included: it isn't secret), rename and remove
-- their own. No insert: only the Edge Function adds a verified passkey.
grant select (id, user_id, credential_id, transports, name, created_at, last_used_at)
  on public.passkeys to authenticated;
grant update (name) on public.passkeys to authenticated;
grant delete on public.passkeys to authenticated;
create policy passkeys_select_own on public.passkeys for select to authenticated
  using (user_id = (select auth.uid()));
create policy passkeys_update_own on public.passkeys for update to authenticated
  using (user_id = (select auth.uid())) with check (user_id = (select auth.uid()));
create policy passkeys_delete_own on public.passkeys for delete to authenticated
  using (user_id = (select auth.uid()));

-- ---------------------------------------------------------- private tables
-- One-use WebAuthn challenges (5 min). user_id is set for registration and
-- null for sign-in (discoverable credentials: we learn the user from the
-- credential).
create table private.passkey_challenges (
  id         uuid primary key default gen_random_uuid(),
  user_id    uuid references auth.users (id) on delete cascade,
  kind       text not null check (kind in ('register', 'login')),
  challenge  text not null check (challenge ~ '^[A-Za-z0-9_-]{16,128}$'),
  expires_at timestamptz not null default now() + interval '5 minutes'
);
create index passkey_challenges_exp_idx on private.passkey_challenges (expires_at);

create table private.recovery_codes (
  user_id    uuid primary key references auth.users (id) on delete cascade,
  code_hash  text not null check (code_hash ~ '^[0-9a-f]{64}$'),
  created_at timestamptz not null default now()
);

-- Failed attempts by key: 'passkey:<credential id>', 'recover:<user id>',
-- 'ip:<sha256 of ip>'. Old rows are pruned as new ones arrive.
create table private.auth_failures (
  key text not null check (char_length(key) <= 200),
  at  timestamptz not null default now()
);
create index auth_failures_key_idx on private.auth_failures (key, at);

-- -------------------------------------------------------- partner helpers
create function private.is_partner_account() returns boolean
language sql stable security definer set search_path = '' as $$
  select (select auth.uid()) is not null
     and not private.is_anonymous()
     and not exists (select 1 from public.devices d where d.auth_user_id = (select auth.uid()))
$$;
revoke all on function private.is_partner_account() from public;

-- Partner: set (or replace) the recovery code. The code is made on the
-- phone (≥ 100 bits of randomness) and only its SHA-256 is sent.
create function public.set_recovery_code(p_hash text)
returns void
language plpgsql volatile security definer set search_path = '' as $$
begin
  if not private.is_partner_account() then
    raise exception 'only a partner account has a recovery code' using errcode = '42501';
  end if;
  if p_hash is null or p_hash !~ '^[0-9a-f]{64}$' then
    raise exception 'send the SHA-256 of the code, never the code' using errcode = '22023';
  end if;
  insert into private.recovery_codes (user_id, code_hash) values ((select auth.uid()), p_hash)
  on conflict (user_id) do update set code_hash = excluded.code_hash, created_at = now();
end $$;

create function public.has_recovery_code()
returns boolean
language sql stable security definer set search_path = '' as $$
  select exists (select 1 from private.recovery_codes r where r.user_id = (select auth.uid()))
$$;

revoke all on function public.set_recovery_code(text), public.has_recovery_code() from public, anon;
grant execute on function public.set_recovery_code(text), public.has_recovery_code() to authenticated;

-- ------------------------------------------------ service_role (Edge Fn)
-- Lockout: 5 failures in 15 min per key (IP keys: 30) locks that key for
-- the rest of the window.
create function private.failure_limit(p_key text) returns integer
language sql immutable set search_path = '' as $$
  select case when p_key like 'ip:%' then 30 else 5 end
$$;

create function public.svc_auth_locked(p_key text)
returns boolean
language sql stable security definer set search_path = '' as $$
  select (select count(*) from private.auth_failures f
           where f.key = p_key and f.at > now() - interval '15 minutes')
         >= private.failure_limit(p_key)
$$;

create function public.svc_auth_failed(p_key text)
returns void
language plpgsql volatile security definer set search_path = '' as $$
begin
  delete from private.auth_failures where at < now() - interval '1 day';
  insert into private.auth_failures (key) values (left(p_key, 200));
end $$;

create function public.svc_auth_clear(p_key text)
returns void
language sql volatile security definer set search_path = '' as $$
  delete from private.auth_failures where key = p_key
$$;

-- Partner check for the Edge Function: a real (non-anonymous) partner user.
create function private.user_is_partner(p_user uuid) returns boolean
language sql stable security definer set search_path = '' as $$
  select exists (select 1 from auth.users u where u.id = p_user and not coalesce(u.is_anonymous, false))
     and not exists (select 1 from public.devices d where d.auth_user_id = p_user)
$$;
revoke all on function private.user_is_partner(uuid) from public;

create function public.svc_challenge_new(p_user uuid, p_kind text, p_challenge text)
returns uuid
language plpgsql volatile security definer set search_path = '' as $$
declare v_id uuid;
begin
  if p_kind = 'register' and (p_user is null or not private.user_is_partner(p_user)) then
    raise exception 'only a partner account can add a passkey' using errcode = '42501';
  end if;
  delete from private.passkey_challenges where expires_at < now();
  insert into private.passkey_challenges (user_id, kind, challenge)
  values (case when p_kind = 'register' then p_user end, p_kind, p_challenge)
  returning id into v_id;
  return v_id;
end $$;

-- Single use: the row is deleted as it is read. NULL if missing/expired.
create function public.svc_challenge_take(p_id uuid, p_kind text)
returns table (challenge text, user_id uuid)
language plpgsql volatile security definer set search_path = '' as $$
begin
  return query
    with gone as (
      delete from private.passkey_challenges c
       where c.id = p_id and c.kind = p_kind
      returning c.challenge, c.user_id, c.expires_at
    )
    select g.challenge, g.user_id from gone g where g.expires_at > now();
end $$;

create function public.svc_passkey_add(
  p_user uuid, p_credential_id text, p_public_key text, p_counter bigint,
  p_transports text[], p_name text
) returns uuid
language plpgsql volatile security definer set search_path = '' as $$
declare v_id uuid;
begin
  if not private.user_is_partner(p_user) then
    raise exception 'only a partner account can add a passkey' using errcode = '42501';
  end if;
  if (select count(*) from public.passkeys where user_id = p_user) >= 10 then
    raise exception 'this account already has 10 passkeys' using errcode = '54000';
  end if;
  insert into public.passkeys (user_id, credential_id, public_key, counter, transports, name)
  values (p_user, p_credential_id, p_public_key, coalesce(p_counter, 0),
          coalesce(p_transports, '{}'), coalesce(nullif(btrim(p_name), ''), 'Passkey'))
  returning id into v_id;
  return v_id;
end $$;

-- Credential ids already on the account (so a phone isn't registered twice).
create function public.svc_passkey_ids(p_user uuid)
returns table (credential_id text, transports text[])
language sql stable security definer set search_path = '' as $$
  select k.credential_id, k.transports from public.passkeys k where k.user_id = p_user
$$;

create function public.svc_passkey_get(p_credential_id text)
returns table (user_id uuid, public_key text, counter bigint, transports text[])
language sql stable security definer set search_path = '' as $$
  select k.user_id, k.public_key, k.counter, k.transports
    from public.passkeys k where k.credential_id = p_credential_id
$$;

-- After a good assertion. The counter must not go backwards (a cloned
-- authenticator); synced passkeys report 0 and stay 0, which is allowed.
create function public.svc_passkey_used(p_credential_id text, p_counter bigint)
returns boolean
language plpgsql volatile security definer set search_path = '' as $$
begin
  update public.passkeys
     set counter = greatest(counter, coalesce(p_counter, 0)), last_used_at = now()
   where credential_id = p_credential_id
     and (coalesce(p_counter, 0) = 0 or coalesce(p_counter, 0) > counter);
  return found;
end $$;

-- Recovery: email + code -> user id (code is used up), or NULL. Counts the
-- failure and refuses while locked. The caller then sets the new password.
create function public.svc_recovery_use(p_email text, p_code_hash text)
returns uuid
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_user uuid;
  v_key  text;
begin
  select u.id into v_user from auth.users u
   where lower(u.email) = lower(btrim(p_email)) and not coalesce(u.is_anonymous, false);
  -- Unknown emails are counted under the email, so probing looks the same.
  v_key := 'recover:' || coalesce(v_user::text, lower(btrim(coalesce(p_email, ''))));
  if public.svc_auth_locked(v_key) then
    raise exception 'too many tries, wait 15 minutes' using errcode = '54000';
  end if;
  delete from private.recovery_codes r
   where r.user_id = v_user and r.code_hash = p_code_hash;
  if not found then
    perform public.svc_auth_failed(v_key);
    return null;
  end if;
  perform public.svc_auth_clear(v_key);
  return v_user;
end $$;

revoke all on function
  public.svc_auth_locked(text), public.svc_auth_failed(text), public.svc_auth_clear(text),
  public.svc_challenge_new(uuid, text, text), public.svc_challenge_take(uuid, text),
  public.svc_passkey_add(uuid, text, text, bigint, text[], text), public.svc_passkey_ids(uuid),
  public.svc_passkey_get(text), public.svc_passkey_used(text, bigint),
  public.svc_recovery_use(text, text)
  from public, anon, authenticated;
grant execute on function
  public.svc_auth_locked(text), public.svc_auth_failed(text), public.svc_auth_clear(text),
  public.svc_challenge_new(uuid, text, text), public.svc_challenge_take(uuid, text),
  public.svc_passkey_add(uuid, text, text, bigint, text[], text), public.svc_passkey_ids(uuid),
  public.svc_passkey_get(text), public.svc_passkey_used(text, bigint),
  public.svc_recovery_use(text, text)
  to service_role;
revoke all on function private.failure_limit(text) from public;

-- --------------------------------------------------------------- Realtime
-- The dashboard refreshes when a device's events arrive.
do $$
begin
  if exists (select 1 from pg_publication where pubname = 'supabase_realtime') then
    alter publication supabase_realtime add table public.device_events, public.unblock_requests;
  end if;
end $$;
