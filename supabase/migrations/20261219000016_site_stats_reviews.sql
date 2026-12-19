-- Site stats and reviews (owner request 2026-12-19).
--
-- * Visits: a page-view count per path per UTC day. No cookies, no IP, no
--   user agent, nothing per visitor: the site calls count_visit() once per
--   page per browser tab session.
-- * Download clicks: a count per platform + version per day, from clicks on
--   the site's download buttons. (GitHub's own download_count per release
--   asset covers every download, past ones too; the stats page reads it.)
-- * Reviews: 1-5 stars, a short text, an optional display name, public or
--   private. Stored only by the `reviews` Edge Function (spam checks, then
--   email to the owner). Public, not hidden reviews are readable by anyone.
-- * Owner: private.site_owners lists who may read the stats and every
--   review and hide public ones. It is filled by hand in the SQL editor
--   (never in the repo):
--     insert into private.site_owners (user_id)
--       select id from auth.users where email = '<owner email>';

create table private.site_owners (
  user_id uuid primary key references auth.users (id) on delete cascade
);

create function private.is_site_owner() returns boolean
language sql stable security definer set search_path = '' as $$
  select not private.is_anonymous()
     and exists (select 1 from private.site_owners o where o.user_id = (select auth.uid()))
$$;
-- Only called from the security definer functions below.
revoke all on function private.is_site_owner() from public, anon, authenticated;

-- --------------------------------------------------------------- counters

create table private.page_views (
  day date not null,
  path text not null,
  n integer not null default 0,
  primary key (day, path)
);

create table private.download_clicks (
  day date not null,
  platform text not null check (platform in ('windows', 'mac', 'chromebook')),
  version text not null,
  n integer not null default 0,
  primary key (day, platform, version)
);

-- The public pages that are counted. Anything else is ignored (returns
-- false), so the table can't be filled with junk paths.
create function private.counted_path(p text) returns boolean
language sql immutable set search_path = '' as $$
  select p in ('/', '/download', '/download/iphone', '/download/android', '/privacy',
               '/support', '/reviews', '/app/')
$$;
revoke all on function private.counted_path(text) from public, anon, authenticated;

create function public.count_visit(p_path text) returns boolean
language plpgsql volatile security definer set search_path = '' as $$
begin
  if p_path is null or not private.counted_path(p_path) then
    return false;
  end if;
  insert into private.page_views as v (day, path, n)
  values ((now() at time zone 'utc')::date, p_path, 1)
  on conflict (day, path) do update set n = v.n + 1;
  return true;
end $$;
revoke all on function public.count_visit(text) from public;
grant execute on function public.count_visit(text) to anon, authenticated;

create function public.count_download(p_platform text, p_version text) returns boolean
language plpgsql volatile security definer set search_path = '' as $$
begin
  if p_platform is null or p_platform not in ('windows', 'mac', 'chromebook')
     or p_version is null or p_version !~ '^[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}$' then
    return false;
  end if;
  insert into private.download_clicks as d (day, platform, version, n)
  values ((now() at time zone 'utc')::date, p_platform, p_version, 1)
  on conflict (day, platform, version) do update set n = d.n + 1;
  return true;
end $$;
revoke all on function public.count_download(text, text) from public;
grant execute on function public.count_download(text, text) to anon, authenticated;

-- ---------------------------------------------------------------- reviews

create table private.reviews (
  id uuid primary key default gen_random_uuid(),
  created_at timestamptz not null default now(),
  stars smallint not null check (stars between 1 and 5),
  body text not null check (char_length(body) between 1 and 1000),
  name text check (name is null or char_length(name) between 1 and 40),
  is_public boolean not null,
  hidden boolean not null default false,
  emailed boolean not null default false
);
create index reviews_public_idx on private.reviews (created_at desc) where is_public and not hidden;

-- Only the Edge Function (service role) stores reviews, after its spam
-- checks. A cap on all reviews per hour stops a flood even if a bot gets
-- through (no per-person limit: nothing about the person is kept).
create function public.submit_review(p_stars integer, p_body text, p_name text, p_public boolean)
returns uuid
language plpgsql volatile security definer set search_path = '' as $$
declare
  v_body text := btrim(regexp_replace(coalesce(p_body, ''), '\s+', ' ', 'g'));
  v_name text := nullif(btrim(regexp_replace(coalesce(p_name, ''), '\s+', ' ', 'g')), '');
  v_id uuid;
begin
  if p_stars is null or p_stars not between 1 and 5 then
    raise exception 'stars must be 1 to 5' using errcode = '22023';
  end if;
  if char_length(v_body) < 1 or char_length(v_body) > 1000 then
    raise exception 'review must be 1 to 1000 characters' using errcode = '22023';
  end if;
  if v_name is not null and char_length(v_name) > 40 then
    raise exception 'name must be at most 40 characters' using errcode = '22023';
  end if;
  if (select count(*) from private.reviews where created_at > now() - interval '1 hour') >= 30 then
    raise exception 'busy: too many reviews this hour' using errcode = '54000';
  end if;
  insert into private.reviews (stars, body, name, is_public)
  values (p_stars, v_body, v_name, coalesce(p_public, false))
  returning id into v_id;
  return v_id;
end $$;
revoke all on function public.submit_review(integer, text, text, boolean) from public, anon, authenticated;
grant execute on function public.submit_review(integer, text, text, boolean) to service_role;

create function public.mark_review_emailed(p_id uuid) returns void
language sql volatile security definer set search_path = '' as $$
  update private.reviews set emailed = true where id = p_id
$$;
revoke all on function public.mark_review_emailed(uuid) from public, anon, authenticated;
grant execute on function public.mark_review_emailed(uuid) to service_role;

-- Anyone: the public, not hidden reviews, newest first. No ids.
create function public.public_reviews()
returns table (stars smallint, body text, name text, created_at timestamptz)
language sql stable security definer set search_path = '' as $$
  select r.stars, r.body, r.name, r.created_at
    from private.reviews r
   where r.is_public and not r.hidden
   order by r.created_at desc
   limit 200
$$;
revoke all on function public.public_reviews() from public;
grant execute on function public.public_reviews() to anon, authenticated;

-- ------------------------------------------------------------------ owner

create function public.am_site_owner() returns boolean
language sql stable security definer set search_path = '' as $$
  select private.is_site_owner()
$$;
revoke all on function public.am_site_owner() from public, anon;
grant execute on function public.am_site_owner() to authenticated;

create function public.owner_reviews()
returns table (id uuid, created_at timestamptz, stars smallint, body text, name text,
               is_public boolean, hidden boolean, emailed boolean)
language plpgsql stable security definer set search_path = '' as $$
begin
  if not private.is_site_owner() then
    raise exception 'owner only' using errcode = '42501';
  end if;
  return query
    select r.id, r.created_at, r.stars, r.body, r.name, r.is_public, r.hidden, r.emailed
      from private.reviews r order by r.created_at desc limit 1000;
end $$;
revoke all on function public.owner_reviews() from public, anon;
grant execute on function public.owner_reviews() to authenticated;

create function public.owner_set_review_hidden(p_id uuid, p_hidden boolean) returns void
language plpgsql volatile security definer set search_path = '' as $$
begin
  if not private.is_site_owner() then
    raise exception 'owner only' using errcode = '42501';
  end if;
  update private.reviews set hidden = coalesce(p_hidden, true) where id = p_id;
  if not found then
    raise exception 'no such review' using errcode = 'P0002';
  end if;
end $$;
revoke all on function public.owner_set_review_hidden(uuid, boolean) from public, anon;
grant execute on function public.owner_set_review_hidden(uuid, boolean) to authenticated;

-- Every count row (they are small: one per path or platform+version a day).
create function public.owner_site_stats() returns jsonb
language plpgsql stable security definer set search_path = '' as $$
begin
  if not private.is_site_owner() then
    raise exception 'owner only' using errcode = '42501';
  end if;
  return jsonb_build_object(
    'today', (now() at time zone 'utc')::date,
    'visits', coalesce((select jsonb_agg(jsonb_build_array(v.day, v.path, v.n) order by v.day, v.path)
                          from private.page_views v), '[]'::jsonb),
    'downloads', coalesce((select jsonb_agg(jsonb_build_array(d.day, d.platform, d.version, d.n) order by d.day)
                             from private.download_clicks d), '[]'::jsonb)
  );
end $$;
revoke all on function public.owner_site_stats() from public, anon;
grant execute on function public.owner_site_stats() to authenticated;

-- Only the functions above touch these tables.
revoke all on private.site_owners, private.page_views, private.download_clicks, private.reviews
  from public, anon, authenticated;
