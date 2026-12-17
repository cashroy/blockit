-- S25: unblock requests end to end.
--
-- A request whose card is gone on the device (let off, closed, left its
-- page, the agent or service restarted) is 'withdrawn', so the partner's
-- phone stops offering an approval nobody waits for. The device says which
-- of its pending requests still wait; every other pending one is withdrawn.

do $$
declare c text;
begin
  for c in
    select conname from pg_constraint
    where conrelid = 'public.unblock_requests'::regclass and contype = 'c'
      and pg_get_constraintdef(oid) like '%status%'
  loop
    execute format('alter table public.unblock_requests drop constraint %I', c);
  end loop;
end $$;
alter table public.unblock_requests add constraint unblock_requests_status_check
  check (status in ('pending', 'approved', 'denied', 'withdrawn'));

-- Device: withdraw its pending requests that aren't in p_keep. Returns how
-- many were withdrawn.
create function public.device_withdraw_unblocks(p_keep uuid[]) returns integer
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_dev uuid := private.my_device_id();
  v_n integer;
begin
  if v_dev is null then
    raise exception 'devices only' using errcode = '42501';
  end if;
  update public.unblock_requests r
     set status = 'withdrawn', decided_at = now()
   where r.device_id = v_dev and r.status = 'pending'
     and not (r.id = any (coalesce(p_keep, '{}'::uuid[])));
  get diagnostics v_n = row_count;
  return v_n;
end $$;
revoke all on function public.device_withdraw_unblocks(uuid[]) from public, anon;
grant execute on function public.device_withdraw_unblocks(uuid[]) to authenticated;

-- Partner: approve or deny (as in S14b), with a clear answer for a
-- withdrawn request.
create or replace function public.decide_unblock_request(
  p_id uuid, p_approve boolean, p_minutes integer, p_expires_ms bigint, p_nonce uuid, p_signature text
) returns void
language plpgsql volatile security definer set search_path = '' as $$
declare v_req public.unblock_requests;
begin
  select * into v_req from public.unblock_requests where id = p_id for update;
  if not found or private.is_anonymous() or not private.is_partner_of(v_req.device_id) then
    raise exception 'no such request' using errcode = 'P0002';
  end if;
  if v_req.status = 'withdrawn' then
    raise exception 'withdrawn: the block screen it came from is gone' using errcode = '22023';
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
