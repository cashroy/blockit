-- S16d: opt-in "Help improve block it." (off by default, consent screen on
-- the PC). Numbers only: when a block happened, which check fired, its
-- score, the app's process name, the strictness, and whether the user said
-- "This is wrong". Never a screenshot, screen text, a title or a URL.
--
-- `install_id` is a random id the PC makes when sharing is turned on (a new
-- one each time it is turned on again). It is not the device id and isn't
-- linked to an account, a person or a device.
--
-- Clients can't read anything: RLS on with no policies, no grants. They
-- write only through submit_improve, which checks every field and rate
-- limits per install and in total (free tier).

create table public.improve_samples (
  id          bigint generated always as identity primary key,
  install_id  uuid not null,
  at          timestamptz not null,
  received_at timestamptz not null default now(),
  app         text not null check (app ~ '^[a-z0-9._ -]{1,64}$'),
  source      text not null check (source in (
                'window_title', 'process', 'browser_url', 'uia_text', 'ocr', 'classifier', 'detector')),
  category    text not null check (category in (
                'explicit_image', 'explicit_text', 'adult_domain', 'suggestive')),
  score       real check (score is null or (score >= 0 and score <= 1)),
  strictness  text not null check (strictness in ('relaxed', 'standard', 'strict')),
  wrong       boolean not null
);

create index improve_samples_install_received on public.improve_samples (install_id, received_at);
create index improve_samples_received on public.improve_samples (received_at);

alter table public.improve_samples enable row level security;
revoke all on public.improve_samples from public, anon, authenticated;

-- One batch (≤ 50) from one install. Limits: 200 per install per hour,
-- 20,000 in total per hour; above that the batch is refused (HTTP 429, the PC drops
-- it). Samples older than 90 days are deleted as new ones come in.
create function public.submit_improve(p_install uuid, p_samples jsonb)
returns integer
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_n   integer;
  v_now timestamptz := now();
begin
  if p_install is null or p_samples is null or jsonb_typeof(p_samples) <> 'array' then
    raise exception 'bad batch' using errcode = '22023';
  end if;
  v_n := jsonb_array_length(p_samples);
  if v_n = 0 then
    return 0;
  end if;
  if v_n > 50 then
    raise exception 'at most 50 samples per batch' using errcode = '22023';
  end if;
  -- Serialise per install so two batches can't both pass the limit.
  perform pg_advisory_xact_lock(hashtextextended(p_install::text, 16));
  if (select count(*) from public.improve_samples
       where install_id = p_install and received_at > v_now - interval '1 hour') + v_n > 200 then
    raise exception 'too many samples, try later' using errcode = 'PT429';
  end if;
  if (select count(*) from public.improve_samples
       where received_at > v_now - interval '1 hour') + v_n > 20000 then
    raise exception 'too many samples, try later' using errcode = 'PT429';
  end if;
  insert into public.improve_samples (install_id, at, app, source, category, score, strictness, wrong)
  select p_install,
         -- The PC's clock: kept within the last 7 days, never ahead of now.
         least(v_now, greatest(v_now - interval '7 days',
               to_timestamp((s ->> 'at_ms')::bigint / 1000.0))),
         s ->> 'app',
         s ->> 'source',
         s ->> 'category',
         (s ->> 'score')::real,
         s ->> 'strictness',
         (s ->> 'wrong')::boolean
    from jsonb_array_elements(p_samples) s;
  delete from public.improve_samples where received_at < v_now - interval '90 days';
  return v_n;
end $$;

revoke all on function public.submit_improve(uuid, jsonb) from public;
grant execute on function public.submit_improve(uuid, jsonb) to anon, authenticated;
