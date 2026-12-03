-- block it. S15b (owner request 2026-12-02): people, not PCs.
--
-- A parent/partner manages a PERSON ("Sam"), and a person has one or more
-- devices. Quotes, verse picks and the built-in quote pack choice belong to
-- the person, so every one of their devices shows the same ones.
--
-- * `people`: one row per person. Every device belongs to exactly one
--   (`devices.person_id`); a new device gets its own person (named like the
--   PC) until a pairing joins it to an existing one.
-- * `partnerships` stay per device (all of S12–S15's access rules keep
--   working), with one invariant kept by triggers: every partner of a
--   person is a partner of every device of that person. Pairing a partner
--   to one device pairs them to the person; leaving (or being removed from)
--   one device leaves the person.
-- * One partner name per account: `partnerships.display_name` is the same
--   on every row of a partner (`set_my_name`).
-- * `content_nudges`: a per-device counter bumped whenever the person's
--   quotes, verse picks or pack choice change. The device listens for it on
--   Realtime and sees it in every check-in, then re-reads its content.
--
-- Privacy: nothing here holds screen content. Pack choice = which built-in
-- quotes (by an 8-hex key of their text) are hidden, and whether the pack
-- is used at all.

-- ------------------------------------------------------------------ people
create table public.people (
  id              uuid primary key default gen_random_uuid(),
  name            text not null check (char_length(btrim(name)) between 1 and 40),
  -- Built-in quote pack: off entirely, or these quotes hidden (key = FNV-1a
  -- 32 of the quote text, 8 lowercase hex; see blockit-core::quotes::key).
  pack_off        boolean not null default false,
  pack_hidden     text[] not null default '{}'
                  check (cardinality(pack_hidden) <= 1000
                         and array_to_string(pack_hidden, ',') ~ '^([0-9a-f]{8}(,[0-9a-f]{8})*)?$'),
  pack_updated_at timestamptz not null default now(),
  created_at      timestamptz not null default now()
);

-- Every existing device becomes its own person (named like the PC).
alter table public.devices add column person_id uuid;
update public.devices set person_id = gen_random_uuid() where person_id is null;
insert into public.people (id, name, created_at)
  select d.person_id, left(btrim(d.name), 40), d.created_at from public.devices d;
alter table public.devices alter column person_id set not null,
  add constraint devices_person_fk foreign key (person_id) references public.people (id);
create index devices_person_idx on public.devices (person_id);

-- A new device gets its own person unless one is given.
create function private.device_new_person() returns trigger
language plpgsql security definer set search_path = '' as $$
begin
  if new.person_id is null then
    insert into public.people (name) values (left(btrim(new.name), 40)) returning id into new.person_id;
  end if;
  return new;
end $$;
create trigger devices_new_person before insert on public.devices
  for each row execute function private.device_new_person();

-- A person with no devices left is gone (their quotes and picks with them).
create function private.device_person_gone() returns trigger
language plpgsql security definer set search_path = '' as $$
begin
  if tg_op = 'DELETE' or new.person_id is distinct from old.person_id then
    delete from public.people pp
     where pp.id = old.person_id
       and not exists (select 1 from public.devices d where d.person_id = old.person_id);
  end if;
  return null;
end $$;
create trigger devices_person_gone after delete or update of person_id on public.devices
  for each row execute function private.device_person_gone();

-- --------------------------------------------------------------- helpers
create function private.my_person_id() returns uuid
language sql stable security definer set search_path = '' as $$
  select d.person_id from public.devices d where d.auth_user_id = (select auth.uid())
$$;

create function private.is_partner_of_person(p_person uuid) returns boolean
language sql stable security definer set search_path = '' as $$
  select exists (
    select 1 from public.partnerships p join public.devices d on d.id = p.device_id
     where d.person_id = p_person and p.partner_id = (select auth.uid())
  )
$$;

create function private.person_verses_enabled(p_person uuid) returns boolean
language sql stable security definer set search_path = '' as $$
  select exists (select 1 from public.devices d where d.person_id = p_person and d.verses_enabled)
$$;

create function private.role_for(p_mode text) returns text
language sql immutable set search_path = '' as $$
  select case p_mode when 'parent' then 'parent' else 'accountability' end
$$;

-- ---------------------------------------------------------- content nudges
create table public.content_nudges (
  device_id   uuid primary key references public.devices (id) on delete cascade,
  content_rev bigint not null default 0,
  changed_at  timestamptz not null default now()
);
insert into public.content_nudges (device_id) select id from public.devices;

create function private.bump_content(p_person uuid) returns void
language sql volatile security definer set search_path = '' as $$
  insert into public.content_nudges (device_id, content_rev, changed_at)
  select d.id, 1, now() from public.devices d where d.person_id = p_person
  on conflict (device_id) do update
    set content_rev = public.content_nudges.content_rev + 1, changed_at = now()
$$;

alter table public.content_nudges enable row level security;
revoke all on public.content_nudges from anon, authenticated;
grant select on public.content_nudges to authenticated;
create policy content_nudges_select on public.content_nudges for select to authenticated
  using (device_id = (select private.my_device_id()));

-- -------------------------------------------- one partner name per account
-- Each partner keeps the name of their most recent pairing everywhere.
update public.partnerships p set display_name = x.display_name
  from (select distinct on (partner_id) partner_id, display_name
          from public.partnerships order by partner_id, paired_at desc) x
 where x.partner_id = p.partner_id and p.display_name <> x.display_name;

-- ------------------------------------- partnerships follow the person
-- A partner added to one device is added to the person's other devices
-- (role from each device's mode). Re-entry finds the rows already there.
create function private.partnership_spread() returns trigger
language plpgsql security definer set search_path = '' as $$
declare
  v_person uuid;
begin
  select d.person_id into v_person from public.devices d where d.id = new.device_id;
  insert into public.partnerships (device_id, partner_id, role, display_name, paired_at)
  select d.id, new.partner_id, private.role_for(d.mode), new.display_name, new.paired_at
    from public.devices d
   where d.person_id = v_person and d.id <> new.device_id
  on conflict (device_id, partner_id) do nothing;
  return null;
end $$;
create trigger partnerships_spread after insert on public.partnerships
  for each row execute function private.partnership_spread();

-- Leaving (or being removed from) one device leaves the whole person, and
-- their quotes and verse picks for that person go too. Not when the device
-- itself is being deleted (its person keeps the partner on other devices).
-- The rows removed here don't log another `partner_left` (see below).
create function private.partnership_unspread() returns trigger
language plpgsql security definer set search_path = '' as $$
declare
  v_person uuid;
begin
  select d.person_id into v_person from public.devices d where d.id = old.device_id;
  if v_person is null then
    return null;
  end if;
  perform set_config('blockit.leaving', old.partner_id::text || ':' || v_person::text, true);
  delete from public.partnerships p using public.devices d
   where d.id = p.device_id and d.person_id = v_person and p.partner_id = old.partner_id;
  delete from public.quotes q where q.person_id = v_person and q.partner_id = old.partner_id;
  delete from public.verse_picks v where v.person_id = v_person and v.partner_id = old.partner_id;
  return null;
end $$;

-- S14b's partner_left event, once per person (the first device's row).
create or replace function private.partnership_gone() returns trigger
language plpgsql security definer set search_path = '' as $$
declare
  v_person uuid;
begin
  select d.person_id into v_person from public.devices d where d.id = old.device_id;
  if v_person is null then
    return null; -- the device itself is being deleted
  end if;
  if coalesce(current_setting('blockit.leaving', true), '') = old.partner_id::text || ':' || v_person::text then
    return null; -- spread from another device of the same person
  end if;
  if private.my_device_id() is distinct from old.device_id then
    insert into public.device_events (device_id, kind, occurred_at) values (old.device_id, 'partner_left', now());
  end if;
  return null;
end $$;
-- "partnerships_gone" fires before "partnerships_unspread" (name order).
create trigger partnerships_unspread after delete on public.partnerships
  for each row execute function private.partnership_unspread();

-- ------------------------------------------------- quotes per person
drop policy quotes_select on public.quotes;
drop policy quotes_insert on public.quotes;
drop policy quotes_update on public.quotes;
drop policy quotes_delete on public.quotes;
drop policy verse_picks_select on public.verse_picks;
drop policy verse_picks_insert on public.verse_picks;
drop policy verse_picks_delete on public.verse_picks;

alter table public.quotes add column person_id uuid;
update public.quotes q set person_id = d.person_id from public.devices d where d.id = q.device_id;
alter table public.verse_picks add column person_id uuid;
update public.verse_picks v set person_id = d.person_id from public.devices d where d.id = v.device_id;

-- Drop the (device, partner) -> partnerships links and the old unique key.
do $$
declare
  c record;
begin
  for c in
    select con.conname, cls.relname from pg_constraint con
      join pg_class cls on cls.oid = con.conrelid
      join pg_namespace n on n.oid = cls.relnamespace
     where n.nspname = 'public' and cls.relname in ('quotes', 'verse_picks')
       and (con.contype = 'f' and con.confrelid = 'public.partnerships'::regclass
            or con.contype = 'u' and cls.relname = 'verse_picks')
  loop
    execute format('alter table public.%I drop constraint %I', c.relname, c.conname);
  end loop;
end $$;

alter table public.quotes
  alter column person_id set not null,
  alter column device_id drop not null,
  add constraint quotes_person_fk foreign key (person_id) references public.people (id) on delete cascade,
  add constraint quotes_partner_fk foreign key (partner_id) references auth.users (id) on delete cascade;
alter table public.verse_picks
  alter column person_id set not null,
  alter column device_id drop not null,
  add constraint verse_picks_person_fk foreign key (person_id) references public.people (id) on delete cascade,
  add constraint verse_picks_partner_fk foreign key (partner_id) references auth.users (id) on delete cascade,
  add constraint verse_picks_unique unique nulls not distinct (person_id, partner_id, book, chapter, verse_start, verse_end);
drop index public.quotes_device_idx;
drop index public.verse_picks_device_idx;
create index quotes_person_idx on public.quotes (person_id);
create index verse_picks_person_idx on public.verse_picks (person_id);
-- New rows don't name a device; an older dashboard that still sends one gets
-- that device's person.
update public.quotes set device_id = null;
update public.verse_picks set device_id = null;

create function private.content_person_from_device() returns trigger
language plpgsql security definer set search_path = '' as $$
begin
  if new.person_id is null and new.device_id is not null then
    select d.person_id into new.person_id from public.devices d where d.id = new.device_id;
  end if;
  new.device_id := null;
  return new;
end $$;
create trigger quotes_person before insert on public.quotes
  for each row execute function private.content_person_from_device();
create trigger verse_picks_person before insert on public.verse_picks
  for each row execute function private.content_person_from_device();

create function private.partner_quote_count_p(p_person uuid) returns bigint
language sql stable security definer set search_path = '' as $$
  select count(*) from public.quotes q where q.person_id = p_person and q.partner_id = (select auth.uid())
$$;
create function private.partner_verse_count_p(p_person uuid) returns bigint
language sql stable security definer set search_path = '' as $$
  select count(*) from public.verse_picks v where v.person_id = p_person and v.partner_id = (select auth.uid())
$$;

grant insert (person_id) on public.quotes, public.verse_picks to authenticated;

create policy quotes_select on public.quotes for select to authenticated
  using (partner_id = (select auth.uid()) or person_id = (select private.my_person_id()));
create policy quotes_insert on public.quotes for insert to authenticated
  with check (partner_id = (select auth.uid()) and not private.is_anonymous()
              and private.is_partner_of_person(person_id)
              and private.partner_quote_count_p(person_id) < 200);
create policy quotes_update on public.quotes for update to authenticated
  using (partner_id = (select auth.uid())) with check (partner_id = (select auth.uid()));
create policy quotes_delete on public.quotes for delete to authenticated
  using (partner_id = (select auth.uid()));

create policy verse_picks_select on public.verse_picks for select to authenticated
  using (partner_id = (select auth.uid()) or person_id = (select private.my_person_id()));
create policy verse_picks_insert on public.verse_picks for insert to authenticated
  with check (partner_id = (select auth.uid()) and not private.is_anonymous()
              and private.is_partner_of_person(person_id)
              and private.person_verses_enabled(person_id)
              and private.partner_verse_count_p(person_id) < 200);
create policy verse_picks_delete on public.verse_picks for delete to authenticated
  using (partner_id = (select auth.uid()));

-- Content changes nudge the person's devices.
create function private.content_changed() returns trigger
language plpgsql security definer set search_path = '' as $$
begin
  perform private.bump_content(case when tg_op = 'DELETE' then old.person_id else new.person_id end);
  return null;
end $$;
create trigger quotes_nudge after insert or update or delete on public.quotes
  for each row execute function private.content_changed();
create trigger verse_picks_nudge after insert or delete on public.verse_picks
  for each row execute function private.content_changed();

create function private.people_changed() returns trigger
language plpgsql security definer set search_path = '' as $$
begin
  if new.pack_off is distinct from old.pack_off or new.pack_hidden is distinct from old.pack_hidden then
    perform private.bump_content(new.id);
  end if;
  return null;
end $$;
create trigger people_nudge after update on public.people
  for each row execute function private.people_changed();

-- A device that just joined a person needs that person's content.
create function private.device_moved() returns trigger
language plpgsql security definer set search_path = '' as $$
begin
  if tg_op = 'INSERT' then
    insert into public.content_nudges (device_id) values (new.id) on conflict do nothing;
  elsif new.person_id is distinct from old.person_id then
    perform private.bump_content(new.person_id);
  end if;
  return null;
end $$;
create trigger devices_moved after insert or update of person_id on public.devices
  for each row execute function private.device_moved();

-- ------------------------------------------------------------- people RLS
alter table public.people enable row level security;
revoke all on public.people from anon, authenticated;
grant select on public.people to authenticated;
-- A device sees its own person; a partner sees the people they're paired
-- with. Changes only through the functions below.
create policy people_select on public.people for select to authenticated
  using (id = (select private.my_person_id()) or private.is_partner_of_person(id));

-- ------------------------------------------------------------------- RPCs

-- Partner: rename a person they manage (the name partners see; the PC's own
-- name is separate).
create function public.set_person_name(p_person uuid, p_name text)
returns void
language plpgsql volatile security definer set search_path = '' as $$
begin
  if auth.uid() is null or private.is_anonymous() or not private.is_partner_of_person(p_person) then
    raise exception 'not one of your people' using errcode = '42501';
  end if;
  update public.people set name = btrim(p_name) where id = p_person;
end $$;

create function private.check_pack(p_hidden text[]) returns text[]
language plpgsql immutable set search_path = '' as $$
begin
  if p_hidden is null then
    return '{}';
  end if;
  return array(select distinct x from unnest(p_hidden) x order by x);
end $$;

-- Partner: the person's built-in quote pack choice.
create function public.set_person_pack(p_person uuid, p_off boolean, p_hidden text[])
returns void
language plpgsql volatile security definer set search_path = '' as $$
begin
  if auth.uid() is null or private.is_anonymous() or not private.is_partner_of_person(p_person) then
    raise exception 'not one of your people' using errcode = '42501';
  end if;
  update public.people
     set pack_off = coalesce(p_off, false), pack_hidden = private.check_pack(p_hidden), pack_updated_at = now()
   where id = p_person;
end $$;

-- Device: the person's pack choice, as changed in the app on the PC.
create function public.device_set_pack(p_off boolean, p_hidden text[])
returns void
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_person uuid := private.my_person_id();
begin
  if v_person is null then
    raise exception 'not a device' using errcode = '42501';
  end if;
  update public.people
     set pack_off = coalesce(p_off, false), pack_hidden = private.check_pack(p_hidden), pack_updated_at = now()
   where id = v_person;
end $$;

-- Partner: their one name, shown with their quotes and verses on every
-- device they're paired with.
create function public.set_my_name(p_name text)
returns void
language plpgsql volatile security definer set search_path = '' as $$
begin
  if auth.uid() is null or private.is_anonymous() then
    raise exception 'sign in first' using errcode = '42501';
  end if;
  if char_length(btrim(coalesce(p_name, ''))) not between 1 and 40 then
    raise exception 'use 1 to 40 characters' using errcode = '22023';
  end if;
  update public.partnerships set display_name = btrim(p_name) where partner_id = auth.uid();
end $$;

-- Claim (S12 + S14 invites + S15b people). For a code shown on a PC:
--   * a PC nobody is paired with yet may join one of the claimer's people
--     (p_person), or stay its own person, named p_person_name if given;
--   * a PC that already has partners stays with its person (the claimer
--     joins that person).
-- The claimer's name is their existing name if they have one (one name per
-- account, see set_my_name), else p_display_name. At most 5 partners per
-- person. Returns the device id, or NULL when the code is wrong/expired.
drop function public.claim_pairing_code(text, text);
create function public.claim_pairing_code(
  p_code text, p_display_name text, p_person uuid default null, p_person_name text default null
) returns uuid
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_uid    uuid := auth.uid();
  v_pc     public.pairing_codes;
  v_inv    private.partner_invites;
  v_first  uuid;
  v_name   text;
  v_own    uuid;
  v_target uuid;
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
  v_name := coalesce(
    (select p.display_name from public.partnerships p where p.partner_id = v_uid order by p.paired_at desc limit 1),
    btrim(p_display_name));

  select * into v_pc from public.pairing_codes
  where code_hash = private.hash_code(p_code) and expires_at > now()
  for update;
  if found then
    select d.person_id into v_own from public.devices d where d.id = v_pc.device_id;
    v_target := v_own;
    if p_person is not null and p_person <> v_own
       and not exists (select 1 from public.partnerships where device_id = v_pc.device_id) then
      if not private.is_partner_of_person(p_person) then
        raise exception 'not one of your people' using errcode = '42501';
      end if;
      v_target := p_person;
    end if;
    if (select count(distinct p.partner_id) from public.partnerships p
          join public.devices d on d.id = p.device_id
         where d.person_id = v_target and p.partner_id <> v_uid) >= 5 then
      raise exception 'this person already has 5 partners' using errcode = '54000';
    end if;
    if v_target <> v_own then
      update public.devices set person_id = v_target where id = v_pc.device_id;
      insert into public.partnerships (device_id, partner_id, role, display_name)
      select distinct on (p.partner_id) v_pc.device_id, p.partner_id, private.role_for(dv.mode), p.display_name
        from public.partnerships p
        join public.devices d on d.id = p.device_id
        join public.devices dv on dv.id = v_pc.device_id
       where d.person_id = v_target and d.id <> v_pc.device_id
       order by p.partner_id, p.paired_at
      on conflict (device_id, partner_id) do nothing;
    elsif nullif(btrim(coalesce(p_person_name, '')), '') is not null
          and not exists (select 1 from public.partnerships where device_id = v_pc.device_id) then
      update public.people set name = left(btrim(p_person_name), 40) where id = v_own;
    end if;
    insert into public.partnerships (device_id, partner_id, role, display_name)
    values (v_pc.device_id, v_uid, v_pc.role, v_name)
    on conflict (device_id, partner_id) do nothing;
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
    select d.id, d.person_id from private.partner_invite_devices x
      join public.devices d on d.id = x.device_id
      join public.partnerships p on p.device_id = d.id and p.partner_id = v_inv.created_by and p.role = 'parent'
     where x.invite_id = v_inv.id and d.mode = 'parent'
     order by d.created_at
  loop
    if exists (select 1 from public.partnerships where device_id = r.id and partner_id = v_uid)
       or (select count(distinct p.partner_id) from public.partnerships p
             join public.devices d on d.id = p.device_id where d.person_id = r.person_id) < 5 then
      insert into public.partnerships (device_id, partner_id, role, display_name)
      values (r.id, v_uid, 'parent', v_name)
      on conflict (device_id, partner_id) do nothing;
      v_first := coalesce(v_first, r.id);
    end if;
  end loop;
  delete from private.partner_invites where id = v_inv.id; -- single use
  if v_first is null then
    raise exception 'that invite has no devices left to join' using errcode = '54000';
  end if;
  return v_first;
end $$;

-- Check-in now also says which person this device belongs to and the
-- content counter (a change means: re-read quotes, verses, pack choice).
create or replace function public.device_checkin(p_app_version text default null)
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
                 where c.device_id = v_device and c.status = 'pending'),
    'person_id', (select d.person_id from public.devices d where d.id = v_device),
    'content_rev', coalesce((select n.content_rev from public.content_nudges n where n.device_id = v_device), 0));
end $$;

-- ------------------------------------------------------------- grants
revoke all on function
  private.device_new_person(), private.device_person_gone(), private.partnership_spread(),
  private.partnership_unspread(), private.content_person_from_device(), private.content_changed(),
  private.people_changed(), private.device_moved(), private.bump_content(uuid), private.check_pack(text[]),
  private.role_for(text)
  from public, anon, authenticated;
revoke all on function private.my_person_id(), private.is_partner_of_person(uuid),
  private.person_verses_enabled(uuid), private.partner_quote_count_p(uuid),
  private.partner_verse_count_p(uuid) from public, anon;
grant execute on function private.my_person_id(), private.is_partner_of_person(uuid),
  private.person_verses_enabled(uuid), private.partner_quote_count_p(uuid),
  private.partner_verse_count_p(uuid) to authenticated;

revoke all on function public.set_person_name(uuid, text), public.set_person_pack(uuid, boolean, text[]),
  public.device_set_pack(boolean, text[]), public.set_my_name(text),
  public.claim_pairing_code(text, text, uuid, text) from public, anon;
grant execute on function public.set_person_name(uuid, text), public.set_person_pack(uuid, boolean, text[]),
  public.device_set_pack(boolean, text[]), public.set_my_name(text),
  public.claim_pairing_code(text, text, uuid, text) to authenticated;

-- Realtime: devices hear their nudges; dashboards hear their people change.
do $$
begin
  if exists (select 1 from pg_publication where pubname = 'supabase_realtime') then
    alter publication supabase_realtime add table public.content_nudges, public.people;
  end if;
end $$;
