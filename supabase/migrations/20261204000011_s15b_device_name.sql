-- S15b: rename a PC from the website. Any partner or parent of the PC's
-- person may; the PC hears its new name at its next check-in, and push
-- titles read the name when they're sent.

create function public.set_device_name(p_device uuid, p_name text)
returns void
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_name text := btrim(coalesce(p_name, ''));
begin
  if auth.uid() is null or private.is_anonymous() or not exists (
       select 1 from public.devices d
        where d.id = p_device and private.is_partner_of_person(d.person_id)) then
    raise exception 'not one of your devices' using errcode = '42501';
  end if;
  if char_length(v_name) not between 1 and 40 then
    raise exception 'name must be 1 to 40 characters' using errcode = '22023';
  end if;
  update public.devices set name = v_name where id = p_device;
end $$;

revoke all on function public.set_device_name(uuid, text) from public, anon;
grant execute on function public.set_device_name(uuid, text) to authenticated;

-- Check-in also tells the PC its name (it may have been renamed).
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
    'name', (select d.name from public.devices d where d.id = v_device),
    'content_rev', coalesce((select n.content_rev from public.content_nudges n where n.device_id = v_device), 0));
end $$;
