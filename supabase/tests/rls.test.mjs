// RLS + RPC tests for supabase/migrations.
//
//   npm test                         -> PGlite (real Postgres in WASM, no Docker):
//                                       shim + every migration, in memory.
//   DATABASE_URL=postgres://... npm test
//                                    -> an already-migrated database, e.g. a local
//                                       `supabase start` (postgres:postgres@127.0.0.1:54322).
//   + DB_BASE_ROLE=postgres          -> log in as another role (e.g. the CLI's temporary
//                                       `cli_login_postgres`) and act as postgres.
//
// Every test runs inside one transaction that is rolled back, so nothing is
// left behind in either mode. Identities are switched the way PostgREST does
// it: SET LOCAL ROLE authenticated + request.jwt.claims.

import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { randomUUID } from 'node:crypto';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const here = path.dirname(fileURLToPath(import.meta.url));
const migrationsDir = path.join(here, '..', 'migrations');

let db; // { query(sql, params) -> {rows}, exec(sql), close() }
const BASE_ROLE = process.env.DB_BASE_ROLE;

// Back to the test's own superuser-ish identity.
async function resetRole() {
  await db.query('reset role');
  if (BASE_ROLE) await db.query(`set local role ${BASE_ROLE}`);
}

before(async () => {
  if (process.env.DATABASE_URL) {
    const { default: pg } = await import('pg');
    const client = new pg.Client({ connectionString: process.env.DATABASE_URL });
    await client.connect();
    db = {
      query: (s, p) => client.query(s, p),
      exec: (s) => client.query(s),
      close: () => client.end(),
    };
  } else {
    const { PGlite } = await import('@electric-sql/pglite');
    const lite = await PGlite.create();
    db = { query: (s, p) => lite.query(s, p), exec: (s) => lite.exec(s), close: () => lite.close() };
    await db.exec(readFileSync(path.join(here, 'shim', 'supabase_auth_shim.sql'), 'utf8'));
    for (const f of readdirSync(migrationsDir).filter((f) => f.endsWith('.sql')).sort()) {
      try {
        await db.exec(readFileSync(path.join(migrationsDir, f), 'utf8'));
      } catch (e) {
        throw new Error(`migration ${f} failed: ${e.message}`);
      }
    }
  }
});

after(async () => db && db.close());

// ------------------------------------------------------------------ helpers

const KEY = (c) => c.repeat(43) + '='; // valid-looking base64 Ed25519 key

function scenario(name, fn) {
  test(name, async () => {
    await db.exec('begin');
    let sp = 0;
    const s = {
      async user({ anon = false } = {}) {
        const id = randomUUID();
        await resetRole();
        await db.query('insert into auth.users (id, email, is_anonymous) values ($1, $2, $3)', [
          id, anon ? null : `${id}@test.invalid`, anon,
        ]);
        return { id, anon };
      },
      async as(u) {
        await resetRole();
        if (u === 'postgres') return;
        if (u === 'service') {
          await db.query("select set_config('request.jwt.claims', '{\"role\":\"service_role\"}', true)");
          await db.query('set local role service_role');
          return;
        }
        if (u === null) {
          await db.query("select set_config('request.jwt.claims', '{\"role\":\"anon\"}', true)");
          await db.query('set local role anon');
          return;
        }
        const claims = JSON.stringify({ sub: u.id, role: 'authenticated', is_anonymous: u.anon });
        await db.query("select set_config('request.jwt.claims', $1, true)", [claims]);
        await db.query('set local role authenticated');
      },
      async rows(sql, params) {
        return (await db.query(sql, params)).rows;
      },
      async one(sql, params) {
        const r = (await db.query(sql, params)).rows;
        assert.equal(r.length, 1, `expected 1 row from: ${sql}`);
        return r[0];
      },
      // Expect an error (optionally matching `re`); state is restored.
      async fails(sql, params, re) {
        const name = `sp${++sp}`;
        await db.query(`savepoint ${name}`);
        let err;
        try {
          await db.query(sql, params);
        } catch (e) {
          err = e;
        }
        await db.query(`rollback to savepoint ${name}`);
        assert.ok(err, `expected failure: ${sql}`);
        if (re) assert.match(err.message, re);
        return err;
      },
      // A device: anonymous user + registered row.
      async device(name = 'PC', mode = 'self') {
        const u = await s.user({ anon: true });
        await s.as(u);
        const { register_device: id } = await s.one(
          "select public.register_device($1, 'windows', $2, $3, '0.12.0')", [name, mode, KEY('A')]);
        return { ...u, deviceId: id };
      },
      async partner() {
        return s.user();
      },
      async pair(device, partner, display = 'Mum') {
        await s.as(device);
        const { code } = await s.one('select * from public.create_pairing_code()');
        await s.as(partner);
        const { claim_pairing_code: got } = await s.one('select public.claim_pairing_code($1, $2)', [code, display]);
        assert.equal(got, device.deviceId);
        return code;
      },
    };
    try {
      await fn(s);
    } finally {
      await resetRole().catch(() => {});
      await db.exec('rollback');
    }
  });
}

// ---------------------------------------------------- devices + pairing

scenario('a device registers once and sees only its own row', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  await s.as(a);
  const rows = await s.rows('select id, name from public.devices');
  assert.deepEqual(rows.map((r) => r.id), [a.deviceId]);
  await s.fails("select public.register_device('again', 'windows', 'self', $1)", [KEY('B')], /already has a device/);
  await s.as(b);
  assert.deepEqual((await s.rows('select id from public.devices')).map((r) => r.id), [b.deviceId]);
});

scenario('bad device fields are rejected', async (s) => {
  const u = await s.user({ anon: true });
  await s.as(u);
  await s.fails("select public.register_device('x', 'linux', 'self', $1)", [KEY('A')], /check/);
  await s.fails("select public.register_device('x', 'windows', 'self', 'not-a-key')", [], /check/);
  await s.fails("select public.register_device('', 'windows', 'self', $1)", [KEY('A')], /check/);
});

scenario('anon (not signed in) can read and call nothing', async (s) => {
  const a = await s.device();
  const p = await s.partner();
  await s.pair(a, p);
  await s.as(null);
  for (const t of ['devices', 'partnerships', 'pairing_codes', 'quotes', 'verse_picks', 'bible_books',
    'commands', 'device_events', 'unblock_requests']) {
    await s.fails(`select * from public.${t}`, [], /permission denied/);
  }
  await s.fails("select public.register_device('x', 'windows', 'self', $1)", [KEY('A')], /permission denied/);
  await s.fails("select public.claim_pairing_code('AAAA-AAAA', 'x')", [], /permission denied/);
  await s.fails('select private.my_device_id()', [], /permission denied/);
});

scenario('pairing code: format, single use, replaced by a new one', async (s) => {
  const a = await s.device();
  const p1 = await s.partner();
  const p2 = await s.partner();
  await s.as(a);
  const { code: first } = await s.one('select * from public.create_pairing_code()');
  assert.match(first, /^[A-HJKMNP-Z2-9]{4}-[A-HJKMNP-Z2-9]{4}$/);
  const { code, expires_at } = await s.one('select * from public.create_pairing_code()');
  assert.ok(new Date(expires_at) - Date.now() <= 10 * 60 * 1000 + 5000);
  // the device can't read the stored hash table directly
  await s.fails('select * from public.pairing_codes', [], /permission denied/);

  await s.as(p1);
  assert.equal((await s.one('select public.claim_pairing_code($1, $2) as d', [first, 'Mum'])).d, null, 'old code is dead');
  // normalised: lower case and no dash still match
  const d = (await s.one('select public.claim_pairing_code($1, $2) as d', [code.toLowerCase().replace('-', ' '), 'Mum'])).d;
  assert.equal(d, a.deviceId);
  await s.as(p2);
  assert.equal((await s.one('select public.claim_pairing_code($1, $2) as d', [code, 'Dad'])).d, null, 'single use');
});

scenario('pairing code: expired codes fail', async (s) => {
  const a = await s.device();
  const p = await s.partner();
  await s.as(a);
  const { code } = await s.one('select * from public.create_pairing_code()');
  await s.as('postgres');
  await s.rows("update public.pairing_codes set expires_at = now() - interval '1 second'");
  await s.as(p);
  assert.equal((await s.one('select public.claim_pairing_code($1, $2) as d', [code, 'Mum'])).d, null);
});

scenario('pairing code: wrong guesses are rate limited (10/hour)', async (s) => {
  const a = await s.device();
  const p = await s.partner();
  await s.as(a);
  const { code } = await s.one('select * from public.create_pairing_code()');
  await s.as(p);
  for (let i = 0; i < 10; i++) {
    assert.equal((await s.one("select public.claim_pairing_code('ZZZZ-ZZZZ', 'x') as d")).d, null);
  }
  await s.fails('select public.claim_pairing_code($1, $2)', [code, 'Mum'], /too many wrong codes/);
});

scenario('only email accounts that are not devices can pair', async (s) => {
  const a = await s.device();
  const b = await s.device();
  const anonUser = await s.user({ anon: true });
  await s.as(a);
  const { code } = await s.one('select * from public.create_pairing_code()');
  await s.as(anonUser);
  await s.fails('select public.claim_pairing_code($1, $2)', [code, 'x'], /email account/);
  // a device account with is_anonymous=false still can't be a partner
  await s.as({ id: b.id, anon: false });
  await s.fails('select public.claim_pairing_code($1, $2)', [code, 'x'], /device account/);
  // and a partner can't register a device
  const p = await s.partner();
  await s.pair(a, p);
  await s.as(p);
  await s.fails("select public.register_device('x', 'windows', 'self', $1)", [KEY('C')], /partner account/);
});

scenario('parent-mode devices hand out parent pairings', async (s) => {
  const a = await s.device('Kid PC', 'parent');
  const p = await s.partner();
  await s.pair(a, p, 'Mum');
  await s.as(p);
  assert.equal((await s.one('select role from public.partnerships')).role, 'parent');
});

scenario('at most 5 partners per device', async (s) => {
  const a = await s.device();
  for (let i = 0; i < 5; i++) await s.pair(a, await s.partner(), `P${i}`);
  const p6 = await s.partner();
  await s.as(a);
  const { code } = await s.one('select * from public.create_pairing_code()');
  await s.as(p6);
  await s.fails('select public.claim_pairing_code($1, $2)', [code, 'P6'], /5 partners/);
});

scenario('a partner sees only their own pairing and paired devices', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p1 = await s.partner();
  const p2 = await s.partner();
  const p3 = await s.partner();
  await s.pair(a, p1, 'Mum');
  await s.pair(a, p3, 'Coach');
  await s.pair(b, p2, 'Dad');

  await s.as(p1);
  const mine = await s.rows('select device_id, partner_id, display_name from public.partnerships');
  assert.deepEqual(mine, [{ device_id: a.deviceId, partner_id: p1.id, display_name: 'Mum' }], 'not co-partner p3');
  assert.deepEqual((await s.rows('select id from public.devices')).map((r) => r.id), [a.deviceId]);

  await s.as(p2);
  assert.deepEqual((await s.rows('select id from public.devices')).map((r) => r.id), [b.deviceId]);
  assert.equal((await s.rows('select * from public.partnerships')).length, 1);

  // the device sees all of its own partners, none of B's
  await s.as(a);
  const names = (await s.rows('select display_name from public.partnerships order by 1')).map((r) => r.display_name);
  assert.deepEqual(names, ['Coach', 'Mum']);
});

scenario('partners cannot edit devices; devices edit only allowed columns', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p = await s.partner();
  await s.pair(a, p);

  await s.as(p);
  assert.equal((await s.rows("update public.devices set name = 'hacked' returning 1")).length, 0);
  assert.equal((await s.rows('update public.devices set verses_enabled = true where id = $1 returning 1', [a.deviceId])).length, 0);
  await s.fails('delete from public.devices', [], /permission denied/);

  await s.as(a);
  await s.rows("update public.devices set name = 'Desk', verses_enabled = true");
  await s.fails("update public.devices set last_seen_at = now()", [], /permission denied/);
  await s.fails('update public.devices set auth_user_id = $1', [b.id], /permission denied/);
  await s.fails("update public.devices set public_key = $1", [KEY('Z')], /permission denied/);
  await s.fails('insert into public.devices (auth_user_id, name, platform, mode, public_key) values ($1, $2, $3, $4, $5)',
    [a.id, 'x', 'windows', 'self', KEY('A')], /permission denied/);

  await s.as(b);
  const n = await s.rows("update public.devices set name = 'stolen' where id = $1 returning id", [a.deviceId]);
  assert.equal(n.length, 0, 'B cannot touch A');
  await s.as('postgres');
  assert.equal((await s.one('select name from public.devices where id = $1', [a.deviceId])).name, 'Desk');
});

scenario('a partner may leave (and rename themself); a device cannot drop a partner', async (s) => {
  const a = await s.device();
  const p = await s.partner();
  await s.pair(a, p);
  await s.as(a);
  assert.equal((await s.rows('delete from public.partnerships returning 1')).length, 0);
  assert.equal((await s.rows("update public.partnerships set display_name = 'x' returning 1")).length, 0);
  await s.as(p);
  await s.rows("update public.partnerships set display_name = 'Mother'");
  await s.fails("update public.partnerships set role = 'parent'", [], /permission denied/);
  assert.equal((await s.rows('delete from public.partnerships returning 1')).length, 1);
  assert.equal((await s.rows('select * from public.devices')).length, 0, 'unpaired: device hidden');
});

// --------------------------------------------------------- quotes + verses

scenario('quotes: partner writes for paired devices only, device reads its own', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p1 = await s.partner();
  const p2 = await s.partner();
  await s.pair(a, p1, 'Mum');
  await s.pair(a, p2, 'Coach');

  await s.as(p1);
  const ins = 'insert into public.quotes (device_id, partner_id, text, author) values ($1, $2, $3, $4) returning id';
  const { id } = await s.one(ins, [a.deviceId, p1.id, 'You are stronger than this moment.', 'Mum']);
  await s.fails(ins, [b.deviceId, p1.id, 'x', 'Mum'], /row-level security|foreign key/);
  await s.fails(ins, [a.deviceId, p2.id, 'pretend to be p2', 'Coach'], /row-level security/);
  await s.fails(ins, [a.deviceId, p1.id, 'x'.repeat(201), 'Mum'], /check/);
  await s.fails(ins, [a.deviceId, p1.id, '   ', 'Mum'], /check/);

  await s.as(p2);
  await s.one(ins, [a.deviceId, p2.id, 'One day at a time.', 'Coach']);
  assert.equal((await s.rows('select * from public.quotes')).length, 1, 'p2 sees only own');
  assert.equal((await s.rows("update public.quotes set text = 'mine now' where id = $1 returning 1", [id])).length, 0);
  assert.equal((await s.rows('delete from public.quotes where id = $1 returning 1', [id])).length, 0);

  await s.as(a);
  assert.equal((await s.rows('select * from public.quotes')).length, 2);
  await s.fails(ins, [a.deviceId, a.id, 'self-written', 'me'], /permission denied|row-level security/);
  assert.equal((await s.rows("update public.quotes set text = 'x' returning 1")).length, 0);

  await s.as(b);
  assert.equal((await s.rows('select * from public.quotes')).length, 0, 'B sees none of A');

  await s.as(p1);
  const { updated_at } = await s.one("update public.quotes set text = 'Breathe.' where id = $1 returning updated_at", [id]);
  assert.ok(updated_at);
  await s.fails("update public.quotes set device_id = $1 where id = $2", [b.deviceId, id], /permission denied/);
});

scenario('leaving a pairing removes that partner\'s quotes and verse picks', async (s) => {
  const a = await s.device();
  const p = await s.partner();
  await s.pair(a, p);
  await s.as(a);
  await s.rows('update public.devices set verses_enabled = true');
  await s.as(p);
  await s.rows("insert into public.quotes (device_id, partner_id, text, author) values ($1, $2, 'Hi', 'Mum')", [a.deviceId, p.id]);
  await s.rows("insert into public.verse_picks (device_id, partner_id, book, chapter, verse_start) values ($1, $2, '1CO', 10, 13)", [a.deviceId, p.id]);
  await s.rows('delete from public.partnerships');
  await s.as('postgres');
  assert.equal((await s.one('select count(*)::int as n from public.quotes')).n, 0);
  assert.equal((await s.one('select count(*)::int as n from public.verse_picks')).n, 0);
});

scenario('verse picks: references only, only while the device has verses on', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p = await s.partner();
  await s.pair(a, p, 'Mum');
  const ins = 'insert into public.verse_picks (device_id, partner_id, book, chapter, verse_start, verse_end) values ($1, $2, $3, $4, $5, $6)';

  await s.as(p);
  await s.fails(ins, [a.deviceId, p.id, '1CO', 10, 13, null], /row-level security/, 'off by default');
  await s.as(a);
  await s.rows('update public.devices set verses_enabled = true');
  await s.as(p);
  await s.rows(ins, [a.deviceId, p.id, '1CO', 10, 13, null]);
  await s.rows(ins, [a.deviceId, p.id, 'PSA', 46, 1, 3]);
  await s.fails(ins, [a.deviceId, p.id, '1CO', 10, 13, null], /unique|duplicate/);
  await s.fails(ins, [a.deviceId, p.id, 'XYZ', 1, 1, null], /foreign key/);
  await s.fails(ins, [a.deviceId, p.id, 'JUD', 2, 1, null], /no chapter/);
  await s.fails(ins, [a.deviceId, p.id, 'PSA', 1, 3, 2], /check/);
  await s.fails(ins, [a.deviceId, p.id, 'PSA', 1, 1, 9], /check/, 'max 6 verses');
  await s.fails(ins, [b.deviceId, p.id, 'PSA', 23, 1, null], /row-level security|foreign key/);
  // no column exists for verse text
  await s.fails("insert into public.verse_picks (device_id, partner_id, book, chapter, verse_start, text) values ($1, $2, 'PSA', 23, 1, 'x')", [a.deviceId, p.id], /column/);

  await s.as(a);
  assert.equal((await s.rows('select * from public.verse_picks')).length, 2);
  assert.equal((await s.rows('select * from public.bible_books')).length, 66);
  await s.as(b);
  assert.equal((await s.rows('select * from public.verse_picks')).length, 0);
});

// ------------------------------------------------------------ remote (S13)

scenario('commands: partner issues for paired device only; seq rises per device', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p = await s.partner();
  const q = await s.partner();
  await s.pair(a, p);
  await s.pair(b, q);

  await s.as(p);
  const c1 = await s.one("select * from public.issue_command($1, 'pause', '{\"minutes\":15}')", [a.deviceId]);
  const c2 = await s.one("select * from public.issue_command($1, 'resume')", [a.deviceId]);
  assert.equal(Number(c1.seq), 1);
  assert.equal(Number(c2.seq), 2);
  await s.fails("select public.issue_command($1, 'pause')", [b.deviceId], /not a partner/);
  await s.fails("select public.issue_command($1, 'format_disk')", [a.deviceId], /check/);
  await s.fails("select public.issue_command($1, 'pause', '{}', 5)", [a.deviceId], /ttl/);
  await s.fails("insert into public.commands (device_id, seq, kind, expires_at) values ($1, 9, 'pause', now() + interval '1 hour')",
    [a.deviceId], /permission denied/);

  await s.as(q);
  const cb = await s.one("select * from public.issue_command($1, 'pause')", [b.deviceId]);
  assert.equal(Number(cb.seq), 1, 'seq is per device');
  assert.equal((await s.rows('select * from public.commands')).length, 1, 'q sees only own commands');

  // devices: can't issue, see only their own
  await s.as(a);
  await s.fails("select public.issue_command($1, 'resume')", [a.deviceId], /not a partner/);
  assert.deepEqual((await s.rows('select seq from public.commands order by seq')).map((r) => Number(r.seq)), [1, 2]);
  await s.as(b);
  assert.equal((await s.rows('select * from public.commands')).length, 1);
});

scenario('commands: only the target device can ack, once', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p = await s.partner();
  await s.pair(a, p);
  await s.as(p);
  const { id } = await s.one("select * from public.issue_command($1, 'pause')", [a.deviceId]);
  await s.fails("select public.ack_command($1, 'applied')", [id], /not a device/);
  await s.as(b);
  await s.fails("select public.ack_command($1, 'applied')", [id], /no such pending command/);
  await s.fails("update public.commands set status = 'applied'", [], /permission denied/);
  await s.as(a);
  await s.fails("update public.commands set status = 'applied'", [], /permission denied/);
  await s.fails("select public.ack_command($1, 'deleted')", [id], /status/);
  await s.rows("select public.ack_command($1, 'applied', 'paused 15 min')", [id]);
  await s.fails("select public.ack_command($1, 'rejected')", [id], /no such pending command/);
  await s.as(p);
  assert.equal((await s.one('select status from public.commands where id = $1', [id])).status, 'applied');
});

scenario('uninstall token / reset password carry only an Argon2id hash', async (s) => {
  const a = await s.device();
  const p = await s.partner();
  await s.pair(a, p);
  await s.as(p);
  const hash = '$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA';
  await s.one("select * from public.issue_command($1, 'uninstall_token', $2)",
    [a.deviceId, JSON.stringify({ hash, expires_at_ms: Date.now() + 3600e3 })]);
  await s.fails("select public.issue_command($1, 'uninstall_token', $2)",
    [a.deviceId, JSON.stringify({ token: 'K7Q2-M9XP' })], /never the secret/);
  await s.fails("select public.issue_command($1, 'uninstall_token', $2)",
    [a.deviceId, JSON.stringify({ hash, token: 'K7Q2-M9XP' })], /never the secret/);
  await s.fails("select public.issue_command($1, 'reset_password', $2)",
    [a.deviceId, JSON.stringify({ hash: 'plaintext' })], /never the secret/);
  await s.one("select * from public.issue_command($1, 'reset_password', $2)", [a.deviceId, JSON.stringify({ hash })]);
});

scenario('heartbeat: devices only, updates only their own last_seen_at', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p = await s.partner();
  await s.pair(a, p);
  await s.as(a);
  await s.one("select public.device_heartbeat('0.12.1')");
  await s.as(p);
  await s.fails('select public.device_heartbeat()', [], /not a device/);
  const row = await s.one('select last_seen_at, app_version from public.devices');
  assert.ok(row.last_seen_at);
  assert.equal(row.app_version, '0.12.1');
  await s.as('postgres');
  assert.equal((await s.one('select last_seen_at from public.devices where id = $1', [b.deviceId])).last_seen_at, null);
});

scenario('device events: append-only, own device only, privacy-limited columns', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p = await s.partner();
  await s.pair(a, p);
  const ins = 'insert into public.device_events (device_id, kind, category, app_name, domain, count, occurred_at) values ($1, $2, $3, $4, $5, $6, now())';

  await s.as(a);
  await s.rows(ins, [a.deviceId, 'block', 'explicit_image', 'chrome.exe', null, 3]);
  await s.rows(ins, [a.deviceId, 'service_start', null, null, null, 1]);
  await s.fails(ins, [b.deviceId, 'block', 'explicit_image', 'chrome.exe', null, 1], /row-level security/);
  await s.fails(ins, [a.deviceId, 'screenshot', null, null, null, 1], /check/);
  await s.fails(ins, [a.deviceId, 'block', 'explicit_image', 'C:\\Users\\me\\secret.exe', null, 1], /check/, 'no paths');
  await s.fails(ins, [a.deviceId, 'block', 'explicit_image', 'chrome.exe', 'https://x.com/page?q=1', 1], /check/, 'domain only');
  await s.fails("insert into public.device_events (device_id, kind, occurred_at) values ($1, 'block', now() + interval '1 day')", [a.deviceId], /check/);
  await s.fails("insert into public.device_events (device_id, kind, occurred_at, received_at) values ($1, 'block', now(), now())", [a.deviceId], /permission denied/);
  await s.fails("insert into public.device_events (device_id, kind, occurred_at, window_title) values ($1, 'block', now(), 'x')", [a.deviceId], /column/);
  await s.fails('delete from public.device_events', [], /permission denied/);
  await s.fails("update public.device_events set count = 0", [], /permission denied/);
  assert.equal((await s.rows('select * from public.device_events')).length, 2);

  await s.as(p);
  assert.equal((await s.rows('select * from public.device_events')).length, 2);
  await s.fails(ins, [a.deviceId, 'tamper', null, null, null, 1], /row-level security/, 'partners cannot fake events');
  await s.as(b);
  assert.equal((await s.rows('select * from public.device_events')).length, 0);
});

scenario('unblock requests: device asks, its partners decide, a command is queued', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p = await s.partner();
  const q = await s.partner();
  await s.pair(a, p);
  await s.pair(b, q);

  await s.as(a);
  const { id } = await s.one("insert into public.unblock_requests (device_id, app_name, domain, category) values ($1, 'chrome.exe', 'example.org', 'explicit_image') returning id, status", [a.deviceId]);
  await s.fails("insert into public.unblock_requests (device_id, app_name, status) values ($1, 'chrome.exe', 'approved')", [a.deviceId], /permission denied/);
  await s.fails("insert into public.unblock_requests (device_id, app_name) values ($1, 'chrome.exe')", [b.deviceId], /row-level security/);
  await s.fails("select public.decide_unblock_request($1, true)", [id], /no such request/);

  await s.as(q);
  assert.equal((await s.rows('select * from public.unblock_requests')).length, 0);
  await s.fails("select public.decide_unblock_request($1, true)", [id], /no such request/);

  await s.as(p);
  await s.rows('select public.decide_unblock_request($1, true, 30)', [id]);
  await s.fails('select public.decide_unblock_request($1, false)', [id], /already decided/);
  const cmd = await s.one('select kind, payload, seq from public.commands');
  assert.equal(cmd.kind, 'approve_unblock');
  assert.deepEqual(cmd.payload, { request_id: id, minutes: 30 });

  await s.as(a);
  assert.equal((await s.one('select status from public.unblock_requests')).status, 'approved');
  assert.equal((await s.rows('select * from public.commands')).length, 1);
});

scenario('every public table has RLS on, and anon has no grants', async (s) => {
  await s.as('postgres');
  const noRls = await s.rows(`select c.relname from pg_class c join pg_namespace n on n.oid = c.relnamespace
    where n.nspname = 'public' and c.relkind = 'r' and not c.relrowsecurity`);
  assert.deepEqual(noRls, []);
  const anonGrants = await s.rows(`select table_name, privilege_type from information_schema.role_table_grants
    where grantee = 'anon' and table_schema = 'public'`);
  assert.deepEqual(anonGrants, []);
  const anonFns = await s.rows(`select p.proname from pg_proc p join pg_namespace n on n.oid = p.pronamespace
    where n.nspname in ('public', 'private') and has_function_privilege('anon', p.oid, 'execute')`);
  assert.deepEqual(anonFns, []);
});

// ------------------------------------------------------------------- S13

scenario('S13 check-in: heartbeat + partners + pending count, devices only', async (s) => {
  const a = await s.device('A');
  const p = await s.partner();
  await s.pair(a, p, 'Mum');
  await s.as(p);
  await s.rows("select public.issue_command($1, 'pause', '{\"minutes\":5}')", [a.deviceId]);
  await s.fails('select public.device_checkin()', [], /not a device/);
  await s.as(a);
  const { device_checkin: c } = await s.one("select public.device_checkin('0.13.0')");
  assert.ok(Math.abs(c.now_ms - Date.now()) < 120000);
  assert.equal(c.pending, 1);
  assert.deepEqual(c.partners.map((x) => [x.partner_id, x.display_name, x.role]), [[p.id, 'Mum', 'accountability']]);
  const d = await s.one('select app_version, last_seen_at from public.devices');
  assert.equal(d.app_version, '0.13.0');
  assert.ok(d.last_seen_at);
});

scenario('S13 pending commands: own device, pending only, seq order, expiry in ms', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p = await s.partner();
  await s.pair(a, p);
  await s.as(p);
  await s.rows("select public.issue_command($1, 'pause', '{\"minutes\":5}', 60)", [a.deviceId]);
  await s.rows("select public.issue_command($1, 'resume')", [a.deviceId]);
  await s.as(a);
  let { device_pending_commands: r } = await s.one('select public.device_pending_commands()');
  assert.deepEqual(r.commands.map((c) => [c.seq, c.kind]), [[1, 'pause'], [2, 'resume']]);
  assert.ok(r.commands[0].expires_at_ms - r.now_ms <= 60000 && r.commands[0].expires_at_ms > r.now_ms);
  assert.equal(r.commands[0].issued_by, p.id);
  await s.rows("select public.ack_command($1, 'applied')", [r.commands[0].id]);
  ({ device_pending_commands: r } = await s.one('select public.device_pending_commands()'));
  assert.deepEqual(r.commands.map((c) => c.seq), [2]);
  await s.as(b);
  ({ device_pending_commands: r } = await s.one('select public.device_pending_commands()'));
  assert.deepEqual(r.commands, []);
  await s.as(p);
  await s.fails('select public.device_pending_commands()', [], /not a device/);
});

scenario('S13 events: detail is a short word list, new kinds allowed', async (s) => {
  const a = await s.device('A');
  await s.as(a);
  const ins = 'insert into public.device_events (device_id, kind, detail, occurred_at) values ($1, $2, $3, now())';
  await s.rows(ins, [a.deviceId, 'service_stop', 'shutdown']);
  await s.rows(ins, [a.deviceId, 'settings_changed', 'protection,allowlist']);
  await s.rows(ins, [a.deviceId, 'tamper', 'service_gap']);
  await s.fails(ins, [a.deviceId, 'service_stop', 'Someone stopped it at 3am'], /check/);
  await s.fails(ins, [a.deviceId, 'service_stop', 'https://x.com'], /check/);
  await s.fails(ins, [a.deviceId, 'whatever', null], /check/);
});

scenario('S13 device removes a partner: audited, partner notified, others see it', async (s) => {
  const a = await s.device('Laptop');
  const p = await s.partner();
  const q = await s.partner();
  await s.pair(a, p, 'Mum');
  await s.pair(a, q, 'Dad');
  await s.as(p);
  await s.rows("insert into public.quotes (device_id, partner_id, text, author) values ($1, $2, 'Keep going', 'Mum')", [a.deviceId, p.id]);
  await s.as(q);
  await s.fails('select public.device_remove_partner($1)', [p.id], /not a device/);
  await s.as(a);
  await s.rows('select public.device_remove_partner($1)', [p.id]);
  await s.fails('select public.device_remove_partner($1)', [p.id], /no such partner/);
  assert.deepEqual((await s.rows('select partner_id from public.partnerships')).map((r) => r.partner_id), [q.id]);
  await s.as(p);
  assert.equal((await s.rows('select * from public.devices')).length, 0);
  const n = await s.one('select device_name, kind from public.partner_notices');
  assert.deepEqual(n, { device_name: 'Laptop', kind: 'removed_by_device' });
  await s.as(q);
  assert.equal((await s.rows("select * from public.device_events where kind = 'partner_removed'")).length, 1);
  assert.equal((await s.rows('select * from public.partner_notices')).length, 0);
  await s.as('postgres');
  assert.equal((await s.rows('select * from public.quotes')).length, 0);
});

scenario('S13 tamper sweep: silent > 30 min flagged once, clean goodbyes are not', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const c = await s.device('C');
  const fresh = await s.device('D');
  const never = await s.device('E');
  for (const d of [a, b, c, fresh]) {
    await s.as(d);
    await s.rows('select public.device_checkin()');
  }
  await s.as(b);
  await s.rows("insert into public.device_events (device_id, kind, detail, occurred_at) values ($1, 'service_stop', 'shutdown', now())", [b.deviceId]);
  await s.as(c);
  await s.rows("insert into public.device_events (device_id, kind, detail, occurred_at) values ($1, 'service_stop', 'stop', now())", [c.deviceId]);
  await s.as('postgres');
  await s.rows("update public.devices set last_seen_at = now() - interval '31 minutes' where id = any($1)", [[a.deviceId, b.deviceId, c.deviceId]]);
  assert.equal((await s.one('select private.tamper_sweep() as n')).n, 2, 'A (no goodbye) and C (plain stop)');
  assert.equal((await s.one('select private.tamper_sweep() as n')).n, 0, 'once per silence');
  const flagged = await s.rows("select device_id from public.device_events where kind = 'tamper' and detail = 'silent' order by device_id");
  assert.deepEqual(flagged.map((r) => r.device_id).sort(), [a.deviceId, c.deviceId].sort());
  // A comes back, goes silent again: flagged again.
  await s.as(a);
  await s.rows('select public.device_checkin()');
  await s.as('postgres');
  await s.rows("update public.devices set last_seen_at = now() - interval '40 minutes', silent_flagged_at = now() - interval '50 minutes' where id = $1", [a.deviceId]);
  assert.equal((await s.one('select private.tamper_sweep() as n')).n, 1);
  void fresh; void never;
  await s.as(a);
  await s.fails('select private.tamper_sweep()', [], /permission denied/);
});

// ------------------------------------------------- S14 passkeys + recovery

const CRED = (c) => c.repeat(24);
const SHA = (c) => c.repeat(64);

scenario('S14 passkeys: only the Edge Function adds them; partners list, rename, remove their own', async (s) => {
  const p = await s.partner();
  const q = await s.partner();
  const dev = await s.device();
  // A partner can't insert a passkey (it must be verified by the function).
  await s.as(p);
  await s.fails("insert into public.passkeys (user_id, credential_id, public_key, name) values ($1, $2, $2, 'x')",
    [p.id, CRED('a')], /permission denied/);
  await s.fails('select public.svc_passkey_add($1, $2, $2, 0, $3, $4)', [p.id, CRED('a'), [], 'x'], /permission denied/);
  await s.as('service');
  const id = (await s.one("select public.svc_passkey_add($1, $2, $3, 0, '{internal,hybrid}', 'iPhone') as id",
    [p.id, CRED('a'), CRED('k')])).id;
  await s.one("select public.svc_passkey_add($1, $2, $3, 0, '{}', '  ') as id", [q.id, CRED('b'), CRED('k')]);
  await s.fails("select public.svc_passkey_add($1, $2, $3, 0, '{}', 'x')", [q.id, CRED('a'), CRED('k')], /duplicate|unique/);
  await s.fails("select public.svc_passkey_add($1, $2, $3, 0, '{}', 'x')", [dev.id, CRED('c'), CRED('k')], /partner account/);
  await s.fails("select public.svc_passkey_add($1, 'short', $2, 0, '{}', 'x')", [p.id, CRED('k')], /check/);

  await s.as(p);
  const mine = await s.rows('select id, name, transports from public.passkeys');
  assert.deepEqual(mine, [{ id, name: 'iPhone', transports: ['internal', 'hybrid'] }]);
  await s.rows("update public.passkeys set name = 'My phone' where id = $1", [id]);
  await s.fails('update public.passkeys set counter = 99 where id = $1', [id], /permission denied/);
  await s.fails('update public.passkeys set user_id = $2 where id = $1', [id, q.id], /permission denied/);
  await s.as(q);
  assert.equal((await s.one('select name from public.passkeys')).name, 'Passkey', 'blank name defaults');
  await s.rows('delete from public.passkeys where id = $1', [id]); // not theirs: no-op
  await s.rows("update public.passkeys set name = 'stolen' where id = $1", [id]);
  await s.as(p);
  assert.equal((await s.one('select name from public.passkeys where id = $1', [id])).name, 'My phone');
  await s.rows('delete from public.passkeys where id = $1', [id]);
  assert.equal((await s.rows('select id from public.passkeys')).length, 0);
  await s.fails('select * from public.passkeys', [], /permission denied/); // public_key + counter stay hidden
  await s.as(null);
  await s.fails('select * from public.passkeys', [], /permission denied/);
  await s.fails('select public.svc_passkey_get($1)', [CRED('b')], /permission denied/);
});

scenario('S14 passkeys: at most 10 per account; counter never goes back', async (s) => {
  const p = await s.partner();
  await s.as('service');
  for (let i = 0; i < 10; i++) {
    await s.rows("select public.svc_passkey_add($1, $2, $3, 0, '{}', 'k')", [p.id, CRED(String.fromCharCode(97 + i)), CRED('k')]);
  }
  await s.fails("select public.svc_passkey_add($1, $2, $3, 0, '{}', 'k')", [p.id, CRED('z'), CRED('k')], /10 passkeys/);
  const got = await s.one('select * from public.svc_passkey_get($1)', [CRED('a')]);
  assert.equal(got.user_id, p.id);
  assert.equal((await s.rows('select * from public.svc_passkey_get($1)', [CRED('y')])).length, 0);
  assert.equal((await s.one('select public.svc_passkey_used($1, 5) as ok', [CRED('a')])).ok, true);
  assert.equal((await s.one('select public.svc_passkey_used($1, 5) as ok', [CRED('a')])).ok, false, 'replayed counter');
  assert.equal((await s.one('select public.svc_passkey_used($1, 3) as ok', [CRED('a')])).ok, false, 'went back');
  assert.equal((await s.one('select public.svc_passkey_used($1, 0) as ok', [CRED('b')])).ok, true, 'synced passkeys stay 0');
  assert.equal((await s.one('select public.svc_passkey_used($1, 0) as ok', [CRED('b')])).ok, true);
  const ids = await s.rows('select credential_id from public.svc_passkey_ids($1)', [p.id]);
  assert.equal(ids.length, 10);
});

scenario('S14 challenges: single use, kind-bound, expire, register needs a partner', async (s) => {
  const p = await s.partner();
  const dev = await s.device();
  await s.as(p);
  await s.fails("select public.svc_challenge_new($1, 'register', $2)", [p.id, CRED('c')], /permission denied/);
  await s.as('service');
  const reg = (await s.one("select public.svc_challenge_new($1, 'register', $2) as id", [p.id, CRED('c')])).id;
  const login = (await s.one("select public.svc_challenge_new($1, 'login', $2) as id", [p.id, CRED('d')])).id;
  await s.fails("select public.svc_challenge_new($1, 'register', $2)", [dev.id, CRED('c')], /partner account/);
  await s.fails("select public.svc_challenge_new(null, 'register', $1)", [CRED('c')], /partner account/);
  await s.fails("select public.svc_challenge_new(null, 'login', 'bad challenge!')", [], /check/);
  assert.equal((await s.rows("select * from public.svc_challenge_take($1, 'login')", [reg])).length, 0, 'wrong kind');
  const t = await s.one("select * from public.svc_challenge_take($1, 'register')", [reg]);
  assert.deepEqual(t, { challenge: CRED('c'), user_id: p.id });
  assert.equal((await s.rows("select * from public.svc_challenge_take($1, 'register')", [reg])).length, 0, 'single use');
  const l = await s.one("select * from public.svc_challenge_take($1, 'login')", [login]);
  assert.equal(l.user_id, null, 'login challenges are not tied to a user');
  const old = (await s.one("select public.svc_challenge_new(null, 'login', $1) as id", [CRED('e')])).id;
  await s.as('postgres');
  await s.rows("update private.passkey_challenges set expires_at = now() - interval '1 second' where id = $1", [old]);
  await s.as('service');
  assert.equal((await s.rows("select * from public.svc_challenge_take($1, 'login')", [old])).length, 0, 'expired');
});

scenario('S14 lockout: 5 failures per key (30 per IP) in 15 min, cleared on success', async (s) => {
  const p = await s.partner();
  await s.as('service');
  for (let i = 0; i < 4; i++) await s.rows("select public.svc_auth_failed('passkey:x')");
  assert.equal((await s.one("select public.svc_auth_locked('passkey:x') as l")).l, false);
  await s.rows("select public.svc_auth_failed('passkey:x')");
  assert.equal((await s.one("select public.svc_auth_locked('passkey:x') as l")).l, true);
  for (let i = 0; i < 29; i++) await s.rows("select public.svc_auth_failed('ip:abc')");
  assert.equal((await s.one("select public.svc_auth_locked('ip:abc') as l")).l, false);
  await s.rows("select public.svc_auth_failed('ip:abc')");
  assert.equal((await s.one("select public.svc_auth_locked('ip:abc') as l")).l, true);
  await s.as('postgres');
  await s.rows("update private.auth_failures set at = now() - interval '16 minutes' where key = 'passkey:x'");
  await s.as('service');
  assert.equal((await s.one("select public.svc_auth_locked('passkey:x') as l")).l, false, 'window passed');
  await s.rows("select public.svc_auth_clear('ip:abc')");
  assert.equal((await s.one("select public.svc_auth_locked('ip:abc') as l")).l, false);
  await s.as(p);
  await s.fails("select public.svc_auth_clear('ip:abc')", [], /permission denied/);
});

scenario('S14 recovery code: hash only, single use, locked after 5 wrong tries', async (s) => {
  const p = await s.partner();
  const dev = await s.device();
  const email = `${p.id}@test.invalid`;
  await s.as(p);
  assert.equal((await s.one('select public.has_recovery_code() as h')).h, false);
  await s.fails("select public.set_recovery_code('ABCD-EFGH-JKLM')", [], /SHA-256/);
  await s.rows('select public.set_recovery_code($1)', [SHA('a')]);
  await s.rows('select public.set_recovery_code($1)', [SHA('b')]); // replaced
  assert.equal((await s.one('select public.has_recovery_code() as h')).h, true);
  await s.fails('select * from private.recovery_codes', [], /permission denied/);
  await s.fails('select public.svc_recovery_use($1, $2)', [email, SHA('b')], /permission denied/);
  await s.as(dev);
  await s.fails('select public.set_recovery_code($1)', [SHA('a')], /partner account/);
  await s.as(null);
  await s.fails('select public.set_recovery_code($1)', [SHA('a')], /permission denied/);

  await s.as('service');
  assert.equal((await s.one('select public.svc_recovery_use($1, $2) as u', [email, SHA('a')])).u, null, 'old code');
  assert.equal((await s.one('select public.svc_recovery_use($1, $2) as u', [email.toUpperCase(), SHA('b')])).u, p.id);
  assert.equal((await s.one('select public.svc_recovery_use($1, $2) as u', [email, SHA('b')])).u, null, 'single use');

  await s.as(p);
  await s.rows('select public.set_recovery_code($1)', [SHA('c')]);
  await s.as('service');
  // The good code cleared the count; the 'single use' miss above is 1, so 4 more lock it.
  for (let i = 0; i < 4; i++) {
    assert.equal((await s.one('select public.svc_recovery_use($1, $2) as u', [email, SHA('d')])).u, null);
  }
  await s.fails('select public.svc_recovery_use($1, $2)', [email, SHA('c')], /too many tries/);
  // Unknown emails answer the same way (no account probing).
  assert.equal((await s.one('select public.svc_recovery_use($1, $2) as u', ['nobody@test.invalid', SHA('c')])).u, null);
});

scenario('S14 deleting the auth user removes passkeys, codes and challenges', async (s) => {
  const p = await s.partner();
  await s.as(p);
  await s.rows('select public.set_recovery_code($1)', [SHA('a')]);
  await s.as('service');
  await s.rows("select public.svc_passkey_add($1, $2, $3, 0, '{}', 'k')", [p.id, CRED('a'), CRED('k')]);
  await s.rows("select public.svc_challenge_new($1, 'register', $2)", [p.id, CRED('c')]);
  await s.as('postgres');
  await s.rows('delete from auth.users where id = $1', [p.id]);
  for (const t of ['public.passkeys', 'private.recovery_codes', 'private.passkey_challenges']) {
    assert.equal((await s.rows(`select * from ${t} where user_id = $1`, [p.id])).length, 0, t);
  }
});

// ----------------------------------------------- S14 co-parent invites

scenario('S14 invites: a parent invites another parent to Parent-mode devices; single use', async (s) => {
  const kid1 = await s.device('Kid 1', 'parent');
  const kid2 = await s.device('Kid 2', 'parent');
  const mum = await s.partner();
  const dad = await s.partner();
  const gran = await s.partner();
  await s.pair(kid1, mum, 'Mum');
  await s.pair(kid2, mum, 'Mum');
  await s.as(mum);
  const { code, expires_at } = await s.one('select * from public.create_partner_invite($1)', [[kid1.deviceId, kid2.deviceId]]);
  assert.match(code, /^[A-HJKMNP-Z2-9]{4}-[A-HJKMNP-Z2-9]{4}$/);
  assert.ok(new Date(expires_at) - Date.now() > 23 * 3600 * 1000);
  await s.fails('select public.claim_pairing_code($1, $2)', [code, 'Mum'], /your own invite/);
  await s.as(dad);
  const got = (await s.one('select public.claim_pairing_code($1, $2) as d', [code.toLowerCase(), 'Dad'])).d;
  assert.equal(got, kid1.deviceId);
  const mine = await s.rows('select device_id, role, display_name from public.partnerships order by device_id');
  assert.deepEqual(mine.map((r) => [r.role, r.display_name]), [['parent', 'Dad'], ['parent', 'Dad']]);
  assert.deepEqual(new Set(mine.map((r) => r.device_id)), new Set([kid1.deviceId, kid2.deviceId]));
  await s.as(gran);
  assert.equal((await s.one('select public.claim_pairing_code($1, $2) as d', [code, 'Gran'])).d, null, 'single use');
  // Invites are not readable by anyone through the API.
  await s.fails('select * from private.partner_invites', [], /permission denied/);
});

scenario('S14 invites: not for Self mode, not by non-parents, not to devices you do not manage', async (s) => {
  const own = await s.device('My PC', 'self');
  const kid = await s.device('Kid', 'parent');
  const other = await s.device('Other kid', 'parent');
  const friend = await s.partner();
  const mum = await s.partner();
  await s.pair(own, friend, 'Sam');
  await s.pair(kid, mum, 'Mum');
  await s.as(friend);
  await s.fails('select * from public.create_partner_invite($1)', [[own.deviceId]], /Parent-mode/);
  await s.as(mum);
  await s.fails('select * from public.create_partner_invite($1)', [[kid.deviceId, other.deviceId]], /Parent-mode/);
  await s.fails('select * from public.create_partner_invite($1)', [[]], /1 to 20/);
  await s.as(kid);
  await s.fails('select * from public.create_partner_invite($1)', [[kid.deviceId]], /Parent-mode|sign in/);
  await s.as(null);
  await s.fails('select * from public.create_partner_invite($1)', [[kid.deviceId]], /permission denied/);
  // At most 10 open invites per parent.
  await s.as(mum);
  for (let i = 0; i < 10; i++) await s.rows('select * from public.create_partner_invite($1)', [[kid.deviceId]]);
  await s.fails('select * from public.create_partner_invite($1)', [[kid.deviceId]], /too many open invites/);
});

scenario('S14 invites: expire after 24 h, respect the 5-partner cap, lapse if the inviter left', async (s) => {
  const kid = await s.device('Kid', 'parent');
  const mum = await s.partner();
  await s.pair(kid, mum, 'Mum');
  await s.as(mum);
  const { code: late } = await s.one('select * from public.create_partner_invite($1)', [[kid.deviceId]]);
  const { code: gone } = await s.one('select * from public.create_partner_invite($1)', [[kid.deviceId]]);
  await s.as('postgres');
  await s.rows("update private.partner_invites set expires_at = now() - interval '1 second' where code_hash = private.hash_code($1)", [late]);
  const dad = await s.partner();
  await s.as(dad);
  assert.equal((await s.one('select public.claim_pairing_code($1, $2) as d', [late, 'Dad'])).d, null, 'expired');
  // Mum leaves: her invite can't add anyone any more.
  await s.as(mum);
  await s.rows('delete from public.partnerships where partner_id = $1', [mum.id]);
  await s.as(dad);
  await s.fails('select public.claim_pairing_code($1, $2)', [gone, 'Dad'], /no devices left/);
  // Cap: a full device is skipped.
  const kid2 = await s.device('Kid 2', 'parent');
  const p = [];
  for (let i = 0; i < 5; i++) { p.push(await s.partner()); await s.pair(kid2, p[i], `P${i}`); }
  await s.as(p[0]);
  const { code } = await s.one('select * from public.create_partner_invite($1)', [[kid2.deviceId]]);
  await s.as(dad);
  await s.fails('select public.claim_pairing_code($1, $2)', [code, 'Dad'], /no devices left/);
});

scenario('S14 device_partners: co-parents see each other; Self-mode partners see only themselves', async (s) => {
  const kid = await s.device('Kid', 'parent');
  const pc = await s.device('PC', 'self');
  const mum = await s.partner();
  const dad = await s.partner();
  const a = await s.partner();
  const b = await s.partner();
  await s.pair(kid, mum, 'Mum');
  await s.pair(kid, dad, 'Dad');
  await s.pair(pc, a, 'Ann');
  await s.pair(pc, b, 'Bob');
  await s.as(dad);
  const list = await s.rows('select display_name, role, is_me from public.device_partners($1)', [kid.deviceId]);
  assert.deepEqual(list, [{ display_name: 'Mum', role: 'parent', is_me: false }, { display_name: 'Dad', role: 'parent', is_me: true }]);
  assert.equal((await s.rows('select * from public.device_partners($1)', [pc.deviceId])).length, 0, 'not my device');
  await s.as(a);
  const self = await s.rows('select display_name, is_me from public.device_partners($1)', [pc.deviceId]);
  assert.deepEqual(self, [{ display_name: 'Ann', is_me: true }]);
  await s.as(null);
  await s.fails('select * from public.device_partners($1)', [kid.deviceId], /permission denied/);
});
