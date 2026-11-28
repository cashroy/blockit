-- block it. S12: devices, partners, pairing codes.
--
-- Principals (all are Supabase Auth users):
--   * a DEVICE signs in anonymously (Supabase anonymous sign-in) and owns
--     exactly one `devices` row. The device is the "owner" of its data.
--   * a PARTNER (accountability partner or parent) signs in with email on
--     the web dashboard and is linked to devices through `partnerships`.
-- A user is either a device or a partner, never both.
--
-- Privacy: nothing in this schema can hold screenshots or screen text. Only
-- counts, categories, timestamps, app names (and optionally a domain) ever
-- come from the device.

create schema if not exists private;
revoke all on schema private from public;
grant usage on schema private to authenticated;

-- ---------------------------------------------------------------- devices
create table public.devices (
  id             uuid primary key default gen_random_uuid(),
  auth_user_id   uuid not null unique references auth.users (id) on delete cascade,
  name           text not null check (char_length(name) between 1 and 64),
  platform       text not null check (platform in ('windows', 'macos')),
  mode           text not null check (mode in ('self', 'parent')),
  -- Ed25519 public key, base64 (32 bytes -> 44 chars). The private key stays
  -- in the OS secret store (DPAPI) on the device.
  public_key     text not null check (public_key ~ '^[A-Za-z0-9+/]{43}=$'),
  app_version    text check (char_length(app_version) <= 32),
  -- Opt-in Bible verse option (off by default, set on the device behind the
  -- local password). Partners may only pick verses while this is on.
  verses_enabled boolean not null default false,
  created_at     timestamptz not null default now(),
  last_seen_at   timestamptz
);

-- ------------------------------------------------------------ partnerships
create table public.partnerships (
  device_id    uuid not null references public.devices (id) on delete cascade,
  partner_id   uuid not null references auth.users (id) on delete cascade,
  role         text not null check (role in ('accountability', 'parent')),
  -- Shown on the device, e.g. "Mum" in `"…" — 1 Corinthians 10:13 — Mum`.
  display_name text not null check (char_length(display_name) between 1 and 40),
  paired_at    timestamptz not null default now(),
  primary key (device_id, partner_id)
);
create index partnerships_partner_idx on public.partnerships (partner_id);

-- ----------------------------------------------------------- pairing codes
-- One live code per device, shown on the device screen. Only the SHA-256 of
-- the normalised code is stored. 8 chars from a 31-letter alphabet, 10 min,
-- single use, and claim attempts are rate limited per partner.
create table public.pairing_codes (
  device_id  uuid primary key references public.devices (id) on delete cascade,
  code_hash  text not null unique,
  role       text not null check (role in ('accountability', 'parent')),
  expires_at timestamptz not null,
  created_at timestamptz not null default now()
);

create table private.pairing_failures (
  user_id uuid not null,
  at      timestamptz not null default now()
);
create index pairing_failures_user_idx on private.pairing_failures (user_id, at);

-- ----------------------------------------------------------------- helpers
-- SECURITY DEFINER so policies can use them without recursing through RLS.

create function private.is_anonymous() returns boolean
language sql stable set search_path = '' as $$
  select coalesce((auth.jwt() ->> 'is_anonymous')::boolean, false)
$$;

create function private.my_device_id() returns uuid
language sql stable security definer set search_path = '' as $$
  select d.id from public.devices d where d.auth_user_id = (select auth.uid())
$$;

create function private.is_partner_of(p_device uuid) returns boolean
language sql stable security definer set search_path = '' as $$
  select exists (
    select 1 from public.partnerships p
    where p.device_id = p_device and p.partner_id = (select auth.uid())
  )
$$;

create function private.normalise_code(p_code text) returns text
language sql immutable set search_path = '' as $$
  select upper(regexp_replace(coalesce(p_code, ''), '[^A-Za-z0-9]', '', 'g'))
$$;

create function private.hash_code(p_code text) returns text
language sql immutable set search_path = '' as $$
  select encode(pg_catalog.sha256(convert_to(private.normalise_code(p_code), 'UTF8')), 'hex')
$$;

revoke all on all functions in schema private from public;
grant execute on function private.is_anonymous(), private.my_device_id(),
  private.is_partner_of(uuid) to authenticated;

-- --------------------------------------------------------------------- RLS
alter table public.devices       enable row level security;
alter table public.partnerships  enable row level security;
alter table public.pairing_codes enable row level security;

revoke all on public.devices, public.partnerships, public.pairing_codes from anon, authenticated;

-- devices: a device sees and edits only its own row; partners see the
-- devices they are paired with and can't edit them.
grant select on public.devices to authenticated;
grant update (name, app_version, verses_enabled) on public.devices to authenticated;

create policy devices_select on public.devices for select to authenticated
  using (auth_user_id = (select auth.uid()) or private.is_partner_of(id));
create policy devices_update_self on public.devices for update to authenticated
  using (auth_user_id = (select auth.uid()))
  with check (auth_user_id = (select auth.uid()));

-- partnerships: a partner sees only their own pairing (not co-partners); a
-- device sees all of its partners. A partner may leave; a device can't drop
-- a partner silently (S13 adds an audited path for that).
grant select, delete on public.partnerships to authenticated;
grant update (display_name) on public.partnerships to authenticated;

create policy partnerships_select on public.partnerships for select to authenticated
  using (partner_id = (select auth.uid()) or device_id = (select private.my_device_id()));
create policy partnerships_update_own on public.partnerships for update to authenticated
  using (partner_id = (select auth.uid())) with check (partner_id = (select auth.uid()));
create policy partnerships_delete_own on public.partnerships for delete to authenticated
  using (partner_id = (select auth.uid()));

-- pairing_codes: only through the functions below. No direct access.

-- ------------------------------------------------------------------- RPCs

-- Called once by the device after its anonymous sign-in.
create function public.register_device(
  p_name text, p_platform text, p_mode text, p_public_key text, p_app_version text default null
) returns uuid
language plpgsql security definer set search_path = '' as $$
declare
  v_uid uuid := auth.uid();
  v_id  uuid;
begin
  if v_uid is null then
    raise exception 'not signed in' using errcode = '42501';
  end if;
  if exists (select 1 from public.partnerships where partner_id = v_uid) then
    raise exception 'a partner account cannot register a device' using errcode = '42501';
  end if;
  insert into public.devices (auth_user_id, name, platform, mode, public_key, app_version)
  values (v_uid, p_name, p_platform, p_mode, p_public_key, p_app_version)
  returning id into v_id;
  return v_id;
exception when unique_violation then
  raise exception 'this account already has a device' using errcode = '23505';
end $$;

-- Device: make (or replace) its pairing code. Returns the code as XXXX-XXXX.
create function public.create_pairing_code(p_role text default null)
returns table (code text, expires_at timestamptz)
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_device uuid := private.my_device_id();
  v_mode   text;
  v_role   text;
  v_alpha  constant text := 'ABCDEFGHJKMNPQRSTUVWXYZ23456789'; -- 31, no 0/O/1/I/L
  v_code   text := '';
  v_byte   int;
  v_exp    timestamptz := now() + interval '10 minutes';
begin
  if v_device is null then
    raise exception 'only a registered device can create a pairing code' using errcode = '42501';
  end if;
  select d.mode into v_mode from public.devices d where d.id = v_device;
  v_role := coalesce(p_role, case v_mode when 'parent' then 'parent' else 'accountability' end);
  if v_role not in ('accountability', 'parent') then
    raise exception 'bad role' using errcode = '22023';
  end if;
  -- Unbiased draw from a CSPRNG (gen_random_uuid uses pg_strong_random).
  while char_length(v_code) < 8 loop
    v_byte := get_byte(uuid_send(gen_random_uuid()), 0);
    if v_byte < 248 then -- 248 = 8 * 31
      v_code := v_code || substr(v_alpha, (v_byte % 31) + 1, 1);
    end if;
  end loop;
  insert into public.pairing_codes (device_id, code_hash, role, expires_at)
  values (v_device, private.hash_code(v_code), v_role, v_exp)
  on conflict (device_id) do update
    set code_hash = excluded.code_hash, role = excluded.role,
        expires_at = excluded.expires_at, created_at = now();
  code := substr(v_code, 1, 4) || '-' || substr(v_code, 5, 4);
  expires_at := v_exp;
  return next;
end $$;

-- Partner: claim a code shown on a device. Returns the device id, or NULL if
-- the code is wrong/expired (a failure is recorded; 10 per hour max).
create function public.claim_pairing_code(p_code text, p_display_name text)
returns uuid
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_uid    uuid := auth.uid();
  v_pc     public.pairing_codes;
begin
  if v_uid is null or private.is_anonymous() then
    raise exception 'sign in with an email account to pair' using errcode = '42501';
  end if;
  if exists (select 1 from public.devices where auth_user_id = v_uid) then
    raise exception 'a device account cannot be a partner' using errcode = '42501';
  end if;
  if (select count(*) from private.pairing_failures
      where user_id = v_uid and at > now() - interval '1 hour') >= 10 then
    raise exception 'too many wrong codes, try again later' using errcode = '54000';
  end if;

  select * into v_pc from public.pairing_codes
  where code_hash = private.hash_code(p_code) and expires_at > now()
  for update;
  if not found then
    insert into private.pairing_failures (user_id) values (v_uid);
    return null;
  end if;

  if (select count(*) from public.partnerships where device_id = v_pc.device_id) >= 5 then
    raise exception 'this device already has 5 partners' using errcode = '54000';
  end if;

  insert into public.partnerships (device_id, partner_id, role, display_name)
  values (v_pc.device_id, v_uid, v_pc.role, p_display_name)
  on conflict (device_id, partner_id) do update set display_name = excluded.display_name;
  delete from public.pairing_codes where device_id = v_pc.device_id; -- single use
  return v_pc.device_id;
end $$;

revoke all on function public.register_device(text, text, text, text, text),
  public.create_pairing_code(text), public.claim_pairing_code(text, text) from public, anon;
grant execute on function public.register_device(text, text, text, text, text),
  public.create_pairing_code(text), public.claim_pairing_code(text, text) to authenticated;
