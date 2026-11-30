-- block it. S14 (owner request 2026-11-30): co-parent invites and the
-- partner list.
--
-- A parent can invite another parent to co-manage their Parent-mode
-- devices: create_partner_invite() returns a one-use code (24 h; only its
-- SHA-256 is stored), shown as a QR code / link on the phone. The invited
-- person claims it with claim_pairing_code(), like a code shown on a PC.
--
-- Self mode stays the PC owner's choice: partners are added only from the
-- PC itself (its pairing code), never invited by another partner, and
-- partners there still can't see each other.

create table private.partner_invites (
  id         uuid primary key default gen_random_uuid(),
  code_hash  text not null unique,
  created_by uuid not null references auth.users (id) on delete cascade,
  expires_at timestamptz not null,
  created_at timestamptz not null default now()
);
create table private.partner_invite_devices (
  invite_id uuid not null references private.partner_invites (id) on delete cascade,
  device_id uuid not null references public.devices (id) on delete cascade,
  primary key (invite_id, device_id)
);

create function private.new_code() returns text
language plpgsql volatile set search_path = '' as $$
declare
  v_alpha constant text := 'ABCDEFGHJKMNPQRSTUVWXYZ23456789';
  v_code  text := '';
  v_byte  int;
begin
  while char_length(v_code) < 8 loop
    v_byte := get_byte(uuid_send(gen_random_uuid()), 0);
    if v_byte < 248 then
      v_code := v_code || substr(v_alpha, (v_byte % 31) + 1, 1);
    end if;
  end loop;
  return v_code;
end $$;
revoke all on function private.new_code() from public;

-- Parent: invite another parent to the given devices (all must be
-- Parent-mode devices this parent is paired with). Returns XXXX-XXXX.
create function public.create_partner_invite(p_devices uuid[])
returns table (code text, expires_at timestamptz)
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_uid  uuid := auth.uid();
  v_code text := private.new_code();
  v_exp  timestamptz := now() + interval '24 hours';
  v_id   uuid;
  v_dev  uuid;
begin
  if v_uid is null or private.is_anonymous() then
    raise exception 'sign in first' using errcode = '42501';
  end if;
  if p_devices is null or cardinality(p_devices) = 0 or cardinality(p_devices) > 20 then
    raise exception 'pick 1 to 20 devices' using errcode = '22023';
  end if;
  foreach v_dev in array p_devices loop
    if not exists (
      select 1 from public.partnerships p join public.devices d on d.id = p.device_id
       where p.device_id = v_dev and p.partner_id = v_uid and p.role = 'parent' and d.mode = 'parent'
    ) then
      raise exception 'only a parent can invite, and only to Parent-mode devices' using errcode = '42501';
    end if;
  end loop;
  -- At most 10 live invites per parent.
  delete from private.partner_invites i where i.expires_at < now();
  if (select count(*) from private.partner_invites i where i.created_by = v_uid) >= 10 then
    raise exception 'too many open invites, wait for some to expire' using errcode = '54000';
  end if;
  insert into private.partner_invites (code_hash, created_by, expires_at)
  values (private.hash_code(v_code), v_uid, v_exp) returning id into v_id;
  insert into private.partner_invite_devices (invite_id, device_id)
  select v_id, x from (select distinct unnest(p_devices) as x) s;
  code := substr(v_code, 1, 4) || '-' || substr(v_code, 5, 4);
  expires_at := v_exp;
  return next;
end $$;

-- Claim: a code shown on a PC (S12) or a parent's invite. Same rate limit
-- and answer (device id, or NULL when wrong/expired). An invite adds the
-- claimer as a parent to each invited device that the inviter still
-- manages and that has room (5 partners max); returns the first one.
create or replace function public.claim_pairing_code(p_code text, p_display_name text)
returns uuid
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_uid    uuid := auth.uid();
  v_pc     public.pairing_codes;
  v_inv    private.partner_invites;
  v_first  uuid;
  r        record;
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
  if found then
    if (select count(*) from public.partnerships where device_id = v_pc.device_id) >= 5 then
      raise exception 'this device already has 5 partners' using errcode = '54000';
    end if;
    insert into public.partnerships (device_id, partner_id, role, display_name)
    values (v_pc.device_id, v_uid, v_pc.role, p_display_name)
    on conflict (device_id, partner_id) do update set display_name = excluded.display_name;
    delete from public.pairing_codes where device_id = v_pc.device_id; -- single use
    return v_pc.device_id;
  end if;

  select * into v_inv from private.partner_invites
  where code_hash = private.hash_code(p_code) and expires_at > now()
  for update;
  if not found then
    insert into private.pairing_failures (user_id) values (v_uid);
    return null;
  end if;
  if v_inv.created_by = v_uid then
    raise exception 'that is your own invite: send it to the other parent' using errcode = '22023';
  end if;
  for r in
    select d.id from private.partner_invite_devices x
      join public.devices d on d.id = x.device_id
      join public.partnerships p on p.device_id = d.id and p.partner_id = v_inv.created_by and p.role = 'parent'
     where x.invite_id = v_inv.id and d.mode = 'parent'
     order by d.created_at
  loop
    if exists (select 1 from public.partnerships where device_id = r.id and partner_id = v_uid)
       or (select count(*) from public.partnerships where device_id = r.id) < 5 then
      insert into public.partnerships (device_id, partner_id, role, display_name)
      values (r.id, v_uid, 'parent', p_display_name)
      on conflict (device_id, partner_id) do update set display_name = excluded.display_name;
      v_first := coalesce(v_first, r.id);
    end if;
  end loop;
  delete from private.partner_invites where id = v_inv.id; -- single use
  if v_first is null then
    raise exception 'that invite has no devices left to join' using errcode = '54000';
  end if;
  return v_first;
end $$;

-- Who manages this device. Parent mode: every partner sees the others
-- (names, role, since when) so co-parents know who else is there. Self
-- mode: only yourself (partners stay unknown to each other).
create function public.device_partners(p_device uuid)
returns table (display_name text, role text, paired_at timestamptz, is_me boolean)
language sql stable security definer set search_path = '' as $$
  select p.display_name, p.role, p.paired_at, p.partner_id = (select auth.uid())
    from public.partnerships p
    join public.devices d on d.id = p.device_id
   where p.device_id = p_device
     and private.is_partner_of(p_device)
     and not private.is_anonymous()
     and (d.mode = 'parent' or p.partner_id = (select auth.uid()))
   order by p.paired_at
$$;

revoke all on function public.create_partner_invite(uuid[]), public.device_partners(uuid) from public, anon;
grant execute on function public.create_partner_invite(uuid[]), public.device_partners(uuid) to authenticated;
-- claim_pairing_code keeps its S12 grants (create or replace keeps them).
