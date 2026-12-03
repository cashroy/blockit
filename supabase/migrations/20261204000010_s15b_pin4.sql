-- block it. S15b (owner request 2026-12-04): the app-lock PIN is 4 digits,
-- checked as soon as the 4th digit is typed. PINs set before this are 6
-- digits; the phone asks for a new 4-digit PIN at the next unlock (the old
-- PIN itself proves it's them, see auth-extra pin-set).
--
-- Lockout stays strict: 5 wrong tries delete the PIN and sign the phone
-- out (svc_pin_failed), plus the per-IP limit in auth-extra.

alter table private.app_pins
  add column digits smallint not null default 6 check (digits in (4, 6));

-- How many digits this account's PIN has (NULL: no PIN).
create function public.app_pin_digits()
returns smallint
language sql stable security definer set search_path = '' as $$
  select p.digits from private.app_pins p where p.user_id = (select auth.uid())
$$;

drop function public.svc_pin_set(uuid, text, text, integer);
create function public.svc_pin_set(p_user uuid, p_hash text, p_salt text, p_iterations integer, p_digits smallint default 4)
returns void
language plpgsql volatile security definer set search_path = '' as $$
begin
  if not private.user_is_partner(p_user) then
    raise exception 'only a partner account' using errcode = '42501';
  end if;
  insert into private.app_pins (user_id, hash, salt, iterations, digits)
  values (p_user, p_hash, p_salt, p_iterations, p_digits)
  on conflict (user_id) do update set hash = excluded.hash, salt = excluded.salt,
    iterations = excluded.iterations, digits = excluded.digits, failures = 0, updated_at = now();
end $$;

drop function public.svc_pin_get(uuid);
create function public.svc_pin_get(p_user uuid)
returns table (hash text, salt text, iterations integer, failures integer, digits smallint)
language sql stable security definer set search_path = '' as $$
  select p.hash, p.salt, p.iterations, p.failures, p.digits from private.app_pins p where p.user_id = p_user
$$;

revoke all on function public.app_pin_digits() from public, anon;
grant execute on function public.app_pin_digits() to authenticated;
revoke all on function public.svc_pin_set(uuid, text, text, integer, smallint), public.svc_pin_get(uuid)
  from public, anon, authenticated;
grant execute on function public.svc_pin_set(uuid, text, text, integer, smallint), public.svc_pin_get(uuid)
  to service_role;
