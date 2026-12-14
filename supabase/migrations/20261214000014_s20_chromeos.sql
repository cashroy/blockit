-- S20: Chromebook (Chrome extension) devices register as platform 'chromeos'.
do $$
declare c text;
begin
  for c in
    select conname from pg_constraint
    where conrelid = 'public.devices'::regclass and contype = 'c'
      and pg_get_constraintdef(oid) like '%platform%'
  loop
    execute format('alter table public.devices drop constraint %I', c);
  end loop;
end $$;
alter table public.devices add constraint devices_platform_check
  check (platform in ('windows', 'macos', 'chromeos'));
