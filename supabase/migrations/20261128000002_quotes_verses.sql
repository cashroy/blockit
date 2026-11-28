-- block it. S12: partner-written card quotes and partner Bible verse picks.
-- Both flow TO the device (cached in its config, so they work offline).

-- ------------------------------------------------------------------ quotes
-- Shown on the block card as `"text" — author`. ≈200-char cap so the card
-- layout holds. A partner sees and edits only their own quotes; the device
-- sees every quote written for it.
create table public.quotes (
  id         uuid primary key default gen_random_uuid(),
  device_id  uuid not null,
  partner_id uuid not null,
  text       text not null check (char_length(btrim(text)) between 1 and 200),
  author     text not null check (char_length(btrim(author)) between 1 and 60),
  created_at timestamptz not null default now(),
  updated_at timestamptz not null default now(),
  -- Leaving a pairing removes that partner's quotes.
  foreign key (device_id, partner_id)
    references public.partnerships (device_id, partner_id) on delete cascade
);
create index quotes_device_idx on public.quotes (device_id);

-- ------------------------------------------------------------- Bible books
-- USFM book codes (World English Bible, Protestant 66) with chapter counts,
-- so a pick can be checked. The verse TEXT lives only in the app's embedded
-- pack; the server stores references, never verse text.
create table public.bible_books (
  code     text primary key check (code ~ '^[1-3A-Z][A-Z0-9]{2}$'),
  ord      smallint not null unique,
  name     text not null,
  chapters smallint not null check (chapters between 1 and 150)
);
insert into public.bible_books (code, ord, name, chapters) values
  ('GEN', 1,'Genesis',50),('EXO', 2,'Exodus',40),('LEV', 3,'Leviticus',27),
  ('NUM', 4,'Numbers',36),('DEU', 5,'Deuteronomy',34),('JOS', 6,'Joshua',24),
  ('JDG', 7,'Judges',21),('RUT', 8,'Ruth',4),('1SA', 9,'1 Samuel',31),
  ('2SA',10,'2 Samuel',24),('1KI',11,'1 Kings',22),('2KI',12,'2 Kings',25),
  ('1CH',13,'1 Chronicles',29),('2CH',14,'2 Chronicles',36),('EZR',15,'Ezra',10),
  ('NEH',16,'Nehemiah',13),('EST',17,'Esther',10),('JOB',18,'Job',42),
  ('PSA',19,'Psalms',150),('PRO',20,'Proverbs',31),('ECC',21,'Ecclesiastes',12),
  ('SNG',22,'Song of Solomon',8),('ISA',23,'Isaiah',66),('JER',24,'Jeremiah',52),
  ('LAM',25,'Lamentations',5),('EZK',26,'Ezekiel',48),('DAN',27,'Daniel',12),
  ('HOS',28,'Hosea',14),('JOL',29,'Joel',3),('AMO',30,'Amos',9),
  ('OBA',31,'Obadiah',1),('JON',32,'Jonah',4),('MIC',33,'Micah',7),
  ('NAM',34,'Nahum',3),('HAB',35,'Habakkuk',3),('ZEP',36,'Zephaniah',3),
  ('HAG',37,'Haggai',2),('ZEC',38,'Zechariah',14),('MAL',39,'Malachi',4),
  ('MAT',40,'Matthew',28),('MRK',41,'Mark',16),('LUK',42,'Luke',24),
  ('JHN',43,'John',21),('ACT',44,'Acts',28),('ROM',45,'Romans',16),
  ('1CO',46,'1 Corinthians',16),('2CO',47,'2 Corinthians',13),('GAL',48,'Galatians',6),
  ('EPH',49,'Ephesians',6),('PHP',50,'Philippians',4),('COL',51,'Colossians',4),
  ('1TH',52,'1 Thessalonians',5),('2TH',53,'2 Thessalonians',3),('1TI',54,'1 Timothy',6),
  ('2TI',55,'2 Timothy',4),('TIT',56,'Titus',3),('PHM',57,'Philemon',1),
  ('HEB',58,'Hebrews',13),('JAS',59,'James',5),('1PE',60,'1 Peter',5),
  ('2PE',61,'2 Peter',3),('1JN',62,'1 John',5),('2JN',63,'2 John',1),
  ('3JN',64,'3 John',1),('JUD',65,'Jude',1),('REV',66,'Revelation',22);

-- ------------------------------------------------------------- verse picks
-- A reference like 1CO 10:13 or PSA 46:1-3. The dashboard (S14) only offers
-- references from the app's indexed set; the app ignores any it doesn't have.
create table public.verse_picks (
  id          uuid primary key default gen_random_uuid(),
  device_id   uuid not null,
  partner_id  uuid not null,
  book        text not null references public.bible_books (code),
  chapter     smallint not null check (chapter >= 1),
  verse_start smallint not null check (verse_start between 1 and 176),
  verse_end   smallint check (verse_end is null or verse_end between verse_start + 1 and verse_start + 5),
  created_at  timestamptz not null default now(),
  foreign key (device_id, partner_id)
    references public.partnerships (device_id, partner_id) on delete cascade,
  unique nulls not distinct (device_id, partner_id, book, chapter, verse_start, verse_end)
);
create index verse_picks_device_idx on public.verse_picks (device_id);

create function private.check_verse_chapter() returns trigger
language plpgsql set search_path = '' as $$
begin
  if new.chapter > (select b.chapters from public.bible_books b where b.code = new.book) then
    raise exception '% has no chapter %', new.book, new.chapter using errcode = '23514';
  end if;
  return new;
end $$;
create trigger verse_picks_chapter before insert or update on public.verse_picks
  for each row execute function private.check_verse_chapter();

create function private.touch_updated_at() returns trigger
language plpgsql set search_path = '' as $$
begin new.updated_at := now(); return new; end $$;
create trigger quotes_touch before update on public.quotes
  for each row execute function private.touch_updated_at();

-- Limits checked by policies (definer, so counts see every row).
create function private.partner_quote_count(p_device uuid) returns bigint
language sql stable security definer set search_path = '' as $$
  select count(*) from public.quotes q
  where q.device_id = p_device and q.partner_id = (select auth.uid())
$$;
create function private.partner_verse_count(p_device uuid) returns bigint
language sql stable security definer set search_path = '' as $$
  select count(*) from public.verse_picks v
  where v.device_id = p_device and v.partner_id = (select auth.uid())
$$;
create function private.verses_enabled(p_device uuid) returns boolean
language sql stable security definer set search_path = '' as $$
  select coalesce((select d.verses_enabled from public.devices d where d.id = p_device), false)
$$;
revoke all on function private.partner_quote_count(uuid), private.partner_verse_count(uuid),
  private.verses_enabled(uuid), private.check_verse_chapter(), private.touch_updated_at() from public;
grant execute on function private.partner_quote_count(uuid), private.partner_verse_count(uuid),
  private.verses_enabled(uuid) to authenticated;

-- --------------------------------------------------------------------- RLS
alter table public.quotes      enable row level security;
alter table public.bible_books enable row level security;
alter table public.verse_picks enable row level security;

revoke all on public.quotes, public.bible_books, public.verse_picks from anon, authenticated;

grant select on public.bible_books to authenticated;
create policy bible_books_read on public.bible_books for select to authenticated using (true);

grant select, delete on public.quotes to authenticated;
grant insert (device_id, partner_id, text, author) on public.quotes to authenticated;
grant update (text, author) on public.quotes to authenticated;

create policy quotes_select on public.quotes for select to authenticated
  using (partner_id = (select auth.uid()) or device_id = (select private.my_device_id()));
create policy quotes_insert on public.quotes for insert to authenticated
  with check (partner_id = (select auth.uid()) and private.is_partner_of(device_id)
              and private.partner_quote_count(device_id) < 200);
create policy quotes_update on public.quotes for update to authenticated
  using (partner_id = (select auth.uid())) with check (partner_id = (select auth.uid()));
create policy quotes_delete on public.quotes for delete to authenticated
  using (partner_id = (select auth.uid()));

grant select, delete on public.verse_picks to authenticated;
grant insert (device_id, partner_id, book, chapter, verse_start, verse_end) on public.verse_picks to authenticated;

create policy verse_picks_select on public.verse_picks for select to authenticated
  using (partner_id = (select auth.uid()) or device_id = (select private.my_device_id()));
create policy verse_picks_insert on public.verse_picks for insert to authenticated
  with check (partner_id = (select auth.uid()) and private.is_partner_of(device_id)
              and private.verses_enabled(device_id)
              and private.partner_verse_count(device_id) < 200);
create policy verse_picks_delete on public.verse_picks for delete to authenticated
  using (partner_id = (select auth.uid()));
