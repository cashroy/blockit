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
import { randomBytes, randomUUID } from 'node:crypto';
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
const SIG = 'A'.repeat(86) + '=='; // valid-looking base64 Ed25519 signature
// Expiry from the DB clock (now() = transaction start; a hosted run can take a while).
const CMD = 'select * from public.issue_command($1, $2, $3, (extract(epoch from now()) * 1000)::bigint + $4, gen_random_uuid(), $5)';
const DECIDE = 'select public.decide_unblock_request($1, $2, $3, $4, gen_random_uuid(), $5)';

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
      // S14b: a fresh check ("step-up") + a signing key, so the partner may
      // issue signed commands.
      async ready(p) {
        await resetRole();
        await db.query(`insert into private.stepup_grants (user_id, method, expires_at)
          values ($1, 'passkey', now() + interval '5 minutes')
          on conflict (user_id) do update set expires_at = excluded.expires_at`, [p.id]);
        await s.as(p);
        await db.query('select public.add_signing_key($1, $2)', [randomBytes(32).toString('base64'), 'Test phone']);
      },
      // Issue a signed command as the current identity (signature not checked server-side).
      cmd(device, kind, payload = {}, ttl = 600) {
        return s.one(CMD, [device, kind, JSON.stringify(payload), ttl * 1000, SIG]);
      },
      cmdFails(device, kind, payload = {}, re, ttl = 600) {
        return s.fails(CMD, [device, kind, JSON.stringify(payload), ttl * 1000, SIG], re);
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
    'commands', 'device_events', 'unblock_requests', 'people', 'content_nudges']) {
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

  await s.ready(p);
  await s.ready(q);
  await s.as(p);
  const c1 = await s.cmd(a.deviceId, 'pause', { minutes: 15 });
  const c2 = await s.cmd(a.deviceId, 'resume');
  assert.equal(Number(c1.seq), 1);
  assert.equal(Number(c2.seq), 2);
  await s.cmdFails(b.deviceId, 'pause', {}, /not a partner/);
  await s.cmdFails(a.deviceId, 'format_disk', {}, /check/);
  await s.cmdFails(a.deviceId, 'pause', {}, /expiry/, 5);
  await s.cmdFails(a.deviceId, 'pause', {}, /expiry/, 8 * 86400);
  await s.fails("insert into public.commands (device_id, seq, kind, expires_at) values ($1, 9, 'pause', now() + interval '1 hour')",
    [a.deviceId], /permission denied/);

  await s.as(q);
  const cb = await s.cmd(b.deviceId, 'pause');
  assert.equal(Number(cb.seq), 1, 'seq is per device');
  assert.equal((await s.rows('select * from public.commands')).length, 1, 'q sees only own commands');

  // devices: can't issue, see only their own
  await s.as(a);
  await s.cmdFails(a.deviceId, 'resume', {}, /not a partner/);
  assert.deepEqual((await s.rows('select seq from public.commands order by seq')).map((r) => Number(r.seq)), [1, 2]);
  await s.as(b);
  assert.equal((await s.rows('select * from public.commands')).length, 1);
});

scenario('commands: only the target device can ack, once', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p = await s.partner();
  await s.pair(a, p);
  await s.ready(p);
  const { id } = await s.cmd(a.deviceId, 'pause');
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
  await s.ready(p);
  const hash = '$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA';
  await s.cmd(a.deviceId, 'uninstall_token', { hash, expires_at_ms: Date.now() + 3600e3 });
  await s.cmdFails(a.deviceId, 'uninstall_token', { token: 'K7Q2-M9XP' }, /never the secret/);
  await s.cmdFails(a.deviceId, 'uninstall_token', { hash, token: 'K7Q2-M9XP' }, /never the secret/);
  await s.cmdFails(a.deviceId, 'reset_password', { hash: 'plaintext' }, /never the secret/);
  await s.cmd(a.deviceId, 'reset_password', { hash });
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
  const exp = Date.now() + 600e3;
  await s.fails(DECIDE, [id, true, 15, exp, SIG], /no such request/);

  await s.ready(q);
  assert.equal((await s.rows('select * from public.unblock_requests')).length, 0);
  await s.fails(DECIDE, [id, true, 15, exp, SIG], /no such request/);

  await s.ready(p);
  await s.rows(DECIDE, [id, true, 30, exp, SIG]);
  await s.fails(DECIDE, [id, false, 15, exp, SIG], /already decided/);
  const cmd = await s.one('select kind, payload, seq from public.commands');
  assert.equal(cmd.kind, 'approve_unblock');
  assert.deepEqual(cmd.payload, { request_id: id, minutes: 30 });

  await s.as(a);
  assert.equal((await s.one('select status from public.unblock_requests')).status, 'approved');
  assert.equal((await s.rows('select * from public.commands')).length, 1);
});

scenario('S25 unblock requests: the device withdraws the ones whose card went', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p = await s.partner();
  await s.pair(a, p);
  await s.pair(b, p);

  await s.as(b);
  const { id: other } = await s.one("insert into public.unblock_requests (device_id, app_name) values ($1, 'chrome.exe') returning id", [b.deviceId]);
  await s.as(a);
  const ins = "insert into public.unblock_requests (device_id, app_name, domain) values ($1, 'chrome.exe', $2) returning id";
  const { id: gone } = await s.one(ins, [a.deviceId, 'tube.example']);
  const { id: waits } = await s.one(ins, [a.deviceId, 'video.example']);
  await s.fails("update public.unblock_requests set status = 'withdrawn'", [], /permission denied/);

  // Only the device itself; never a partner or anon.
  await s.as(p);
  await s.fails('select public.device_withdraw_unblocks($1)', [[]], /devices only/);
  await s.as(null);
  await s.fails('select public.device_withdraw_unblocks($1)', [[]], /permission denied/);

  await s.as(a);
  assert.equal((await s.one('select public.device_withdraw_unblocks($1) n', [[waits]])).n, 1);
  assert.equal((await s.one('select public.device_withdraw_unblocks($1) n', [[waits]])).n, 0, 'idempotent');
  const st = Object.fromEntries((await s.rows('select id, status from public.unblock_requests')).map((r) => [r.id, r.status]));
  assert.deepEqual(st, { [gone]: 'withdrawn', [waits]: 'pending' });

  // The partner can't approve a withdrawn one; the waiting one still works.
  await s.ready(p);
  const exp = Date.now() + 600e3;
  await s.fails(DECIDE, [gone, true, 30, exp, SIG], /withdrawn/);
  await s.rows(DECIDE, [waits, true, 30, exp, SIG]);
  assert.equal((await s.rows("select * from public.commands where kind = 'approve_unblock'")).length, 1);

  // A decided request isn't withdrawn later (null keep: withdraw all pending).
  await s.as(a);
  assert.equal((await s.one('select public.device_withdraw_unblocks(null) n')).n, 0);
  assert.equal((await s.one('select status from public.unblock_requests where id = $1', [waits])).status, 'approved');
  // The other device's request is untouched.
  await s.as(b);
  assert.equal((await s.one('select status from public.unblock_requests where id = $1', [other])).status, 'pending');
  assert.equal((await s.one('select public.device_withdraw_unblocks($1) n', [[]])).n, 1);
});

scenario('every public table has RLS on, and anon has no grants (but S16d submit_improve and the site counters/reviews)', async (s) => {
  await s.as('postgres');
  const noRls = await s.rows(`select c.relname from pg_class c join pg_namespace n on n.oid = c.relnamespace
    where n.nspname = 'public' and c.relkind = 'r' and not c.relrowsecurity`);
  assert.deepEqual(noRls, []);
  const anonGrants = await s.rows(`select table_name, privilege_type from information_schema.role_table_grants
    where grantee = 'anon' and table_schema = 'public'`);
  assert.deepEqual(anonGrants, []);
  const anonFns = await s.rows(`select p.proname from pg_proc p join pg_namespace n on n.oid = p.pronamespace
    where n.nspname in ('public', 'private') and has_function_privilege('anon', p.oid, 'execute')`);
  // submit_improve (S16d); the site's visit/download counters and public reviews (site stats).
  assert.deepEqual(anonFns.map((f) => f.proname).sort(), ['count_download', 'count_visit', 'public_reviews', 'submit_improve']);
});

// ------------------------------------------------------------------- S13

scenario('S13 check-in: heartbeat + partners + pending count, devices only', async (s) => {
  const a = await s.device('A');
  const p = await s.partner();
  await s.pair(a, p, 'Mum');
  await s.ready(p);
  await s.cmd(a.deviceId, 'pause', { minutes: 5 });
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
  await s.ready(p);
  await s.cmd(a.deviceId, 'pause', { minutes: 5 }, 60);
  await s.cmd(a.deviceId, 'resume');
  await s.as(a);
  let { device_pending_commands: r } = await s.one('select public.device_pending_commands()');
  assert.deepEqual(r.commands.map((c) => [c.seq, c.kind]), [[1, 'pause'], [2, 'resume']]);
  // now() is the transaction start; the phone picks the expiry a moment later.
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

// ------------------------------------------------------------------ S14b

scenario('S14b signed commands: key + signature always, fresh check for sensitive kinds', async (s) => {
  const a = await s.device('A');
  const p = await s.partner();
  await s.pair(a, p);
  await s.as(p);
  // no signing key yet
  await s.cmdFails(a.deviceId, 'resume', {}, /confirm it's you/);
  // a key needs a fresh check
  await s.fails('select public.add_signing_key($1, $2)', [randomBytes(32).toString('base64'), 'x'], /confirm it's you/);
  await s.ready(p);
  // unsigned / malformed signature
  await s.fails('select * from public.issue_command($1, $2, $3, $4, gen_random_uuid(), $5)',
    [a.deviceId, 'resume', '{}', Date.now() + 600e3, 'not-a-signature'], /signed/);
  await s.fails('select * from public.issue_command($1, $2, $3, $4, null, $5)',
    [a.deviceId, 'resume', '{}', Date.now() + 600e3, SIG], /signed/);
  // approve/deny only through decide_unblock_request
  await s.cmdFails(a.deviceId, 'approve_unblock', { minutes: 5, request_id: randomUUID() }, /decide_unblock_request/);
  // the same nonce can't be queued twice
  const nonce = randomUUID();
  const SQL = 'select * from public.issue_command($1, $2, $3, $4, $5, $6)';
  await s.one(SQL, [a.deviceId, 'resume', '{}', Date.now() + 600e3, nonce, SIG]);
  await s.fails(SQL, [a.deviceId, 'resume', '{}', Date.now() + 600e3, nonce, SIG], /duplicate|unique/);

  // grant expired: resume (tightens) still works, the loosening kinds don't
  await s.as('postgres');
  await s.rows("update private.stepup_grants set expires_at = now() - interval '1 second' where user_id = $1", [p.id]);
  await s.as(p);
  assert.equal((await s.one('select public.stepup_until() as u')).u, null);
  await s.cmd(a.deviceId, 'resume');
  for (const [kind, payload] of [['pause', { minutes: 5 }], ['set_strictness', { strictness: 'relaxed' }],
    ['add_allow', { app: 'x.exe' }], ['uninstall_token', { hash: '$argon2id$x', expires_at_ms: 1 }],
    ['reset_password', { hash: '$argon2id$x', expires_at_ms: 1 }], ['set_allow_youtube', { allow: true }],
    ['approve_update', { version: '1.2.3' }]]) {
    await s.cmdFails(a.deviceId, kind, payload, /confirm it's you/);
  }
  await s.as(a);
  const { id } = await s.one("insert into public.unblock_requests (device_id, app_name) values ($1, 'chrome.exe') returning id", [a.deviceId]);
  await s.as(p);
  await s.fails(DECIDE, [id, true, 15, Date.now() + 600e3, SIG], /confirm it's you/);
  // deny loosens nothing: allowed without a fresh check
  await s.rows(DECIDE, [id, false, 15, Date.now() + 600e3, SIG]);
});

scenario('S14b keys: own only; a device gets its partners\' keys with its commands', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p = await s.partner();
  const q = await s.partner();
  await s.pair(a, p);
  await s.pair(b, q);
  await s.ready(p);
  await s.ready(q);
  await s.as(p);
  const mine = await s.rows('select user_id, public_key from public.partner_keys');
  assert.equal(mine.length, 1);
  assert.equal(mine[0].user_id, p.id);
  await s.fails("insert into public.partner_keys (user_id, public_key, name) values ($1, $2, 'x')",
    [p.id, randomBytes(32).toString('base64')], /permission denied/);
  await s.fails("update public.partner_keys set name = 'y'", [], /permission denied/);
  await s.fails('select public.add_signing_key($1, $2)', ['short', 'x'], /check/);
  await s.cmd(a.deviceId, 'pause', { minutes: 5 });

  await s.as(a);
  const { device_pending_commands: r } = await s.one('select public.device_pending_commands()');
  assert.deepEqual(Object.keys(r.keys), [p.id]);
  assert.deepEqual(r.keys[p.id], [mine[0].public_key]);
  assert.match(r.commands[0].nonce, /^[0-9a-f-]{36}$/);
  assert.equal(r.commands[0].signature, SIG);
  assert.equal((await s.rows('select * from public.partner_keys')).length, 0, 'devices read keys only through the RPC');

  // a removed key no longer reaches the device
  await s.as(p);
  await s.rows('delete from public.partner_keys');
  await s.as(a);
  const { device_pending_commands: r2 } = await s.one('select public.device_pending_commands()');
  assert.deepEqual(r2.keys, {});
});

scenario('S14b step-up from a recent sign-in (JWT amr), partners only; svc_* are service-only', async (s) => {
  const p = await s.partner();
  const a = await s.device('A');
  const now = Math.floor(Date.now() / 1000);
  const asWith = async (u, amr) => {
    await resetRole();
    await db.query("select set_config('request.jwt.claims', $1, true)",
      [JSON.stringify({ sub: u.id, role: 'authenticated', is_anonymous: u.anon, amr })]);
    await db.query('set local role authenticated');
  };
  await asWith(p, [{ method: 'password', timestamp: now - 3600 }]);
  assert.equal((await s.one('select public.stepup_from_signin() as u')).u, null, 'old sign-in');
  assert.equal((await s.one('select public.stepup_until() as u')).u, null);
  await asWith(p, [{ method: 'password', timestamp: now - 3600 }, { method: 'oauth', timestamp: now - 30 }]);
  const { u } = await s.one('select public.stepup_from_signin() as u');
  assert.ok(u && new Date(u) > Date.now() - 60e3);
  assert.ok((await s.one('select public.stepup_until() as u')).u);
  await asWith(a, [{ method: 'anonymous', timestamp: now }]);
  await s.fails('select public.stepup_from_signin()', [], /only a partner/);

  await s.as(p);
  for (const sql of ["select public.svc_stepup_grant($1, 'passkey')", 'select public.svc_stepup_valid($1)',
    'select public.svc_pin_get($1)', 'select public.svc_pin_failed($1)', 'select public.svc_pin_ok($1)',
    'select public.svc_push_gone($1)']) {
    await s.fails(sql, [p.id], /permission denied/);
  }
  await s.fails('select public.svc_push_take()', [], /permission denied/);
  await s.as('service');
  assert.ok((await s.one("select public.svc_stepup_grant($1, 'passkey') as e", [p.id])).e);
  assert.equal((await s.one('select public.svc_stepup_valid($1) as v', [p.id])).v, true);
  await s.fails("select public.svc_stepup_grant($1, 'passkey')", [a.id], /only a partner/);
});

scenario('S14b app PIN: hash only, 5 wrong tries delete it, partner can clear it', async (s) => {
  const p = await s.partner();
  const salt = 'A'.repeat(22);
  const hash = 'B'.repeat(43);
  await s.as('service');
  await s.rows('select public.svc_pin_set($1, $2, $3, 300000)', [p.id, hash, salt]);
  await s.fails('select public.svc_pin_set($1, $2, $3, 10)', [p.id, hash, salt], /check/);
  await s.fails('select public.svc_pin_set($1, $2, $3, 300000)', [p.id, '123456', salt], /check/);
  await s.as(p);
  assert.equal((await s.one('select public.has_app_pin() as h')).h, true);
  await s.fails('select * from private.app_pins', [], /permission denied/);
  await s.as('service');
  for (const left of [4, 3]) assert.equal((await s.one('select public.svc_pin_failed($1) as n', [p.id])).n, left);
  await s.rows('select public.svc_pin_ok($1)', [p.id]);
  assert.equal((await s.one('select failures from public.svc_pin_get($1)', [p.id])).failures, 0);
  for (const left of [4, 3, 2, 1, 0]) assert.equal((await s.one('select public.svc_pin_failed($1) as n', [p.id])).n, left);
  assert.equal((await s.rows('select * from public.svc_pin_get($1)', [p.id])).length, 0, 'deleted after 5');
  await s.rows('select public.svc_pin_set($1, $2, $3, 300000)', [p.id, hash, salt]);
  await s.as(p);
  await s.rows('select public.clear_app_pin()');
  assert.equal((await s.one('select public.has_app_pin() as h')).h, false);
});

scenario('S14b push: own subscriptions; alerts + requests go to the outbox, blocks do not', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p = await s.partner();
  const q = await s.partner();
  await s.pair(a, p);
  await s.pair(b, q);
  const sub = (n) => [`https://push.example.com/send/${n}`, 'B'.repeat(87), 'C'.repeat(22)];
  const INS = 'insert into public.push_subscriptions (endpoint, p256dh, auth) values ($1, $2, $3) returning id';
  await s.as(p);
  const { id: subP } = await s.one(INS, sub('p'));
  await s.fails(INS, ['http://insecure.example.com/x', 'B'.repeat(87), 'C'.repeat(22)], /check/);
  await s.fails('insert into public.push_subscriptions (user_id, endpoint, p256dh, auth) values ($1, $2, $3, $4)',
    [q.id, ...sub('x')], /permission denied/);
  await s.fails('select p256dh from public.push_subscriptions', [], /permission denied/);
  await s.as(q);
  await s.one(INS, sub('q'));
  assert.equal((await s.rows('select id from public.push_subscriptions')).length, 1, 'own only');
  await s.as(a);
  await s.fails(INS, sub('dev'), /row-level security/);

  const ev = 'insert into public.device_events (device_id, kind, detail, occurred_at) values ($1, $2, $3, now())';
  await s.rows(ev, [a.deviceId, 'block', null]);
  await s.rows(ev, [a.deviceId, 'service_stop', 'sleep']);
  await s.rows(ev, [a.deviceId, 'service_stop', 'stop']);
  await s.rows(ev, [a.deviceId, 'protection_off', 'dns']);
  await s.one("insert into public.unblock_requests (device_id, app_name) values ($1, 'chrome.exe') returning id", [a.deviceId]);
  await s.as(b);
  await s.rows(ev, [b.deviceId, 'tamper', 'service_gap']);

  await s.as('service');
  const rows = await s.rows('select * from public.svc_push_take()');
  const forP = rows.filter((r) => r.sub_id === subP);
  assert.deepEqual(forP.map((r) => [r.kind, r.event_kind, r.detail]),
    [['alert', 'service_stop', 'stop'], ['alert', 'protection_off', 'dns'], ['request', null, null]]);
  assert.ok(forP.every((r) => r.device_name === 'A' && r.endpoint.endsWith('/p')));
  assert.deepEqual(rows.filter((r) => r.sub_id !== subP).map((r) => [r.device_name, r.event_kind]), [['B', 'tamper']]);
  assert.equal((await s.rows('select * from public.svc_push_take()')).length, 0, 'sent once');
  await s.rows('select public.svc_push_gone($1)', [subP]);
  await s.as(p);
  assert.equal((await s.rows('select id from public.push_subscriptions')).length, 0);
});

scenario('S14b account deletion cascades; partner_left is visible to the others', async (s) => {
  const a = await s.device('A', 'parent');
  const p = await s.partner();
  const q = await s.partner();
  await s.pair(a, p, 'Mum');
  await s.pair(a, q, 'Dad');
  await s.ready(p);
  await s.as(p);
  await s.one('insert into public.push_subscriptions (endpoint, p256dh, auth) values ($1, $2, $3) returning id',
    ['https://push.example.com/p', 'B'.repeat(87), 'C'.repeat(22)]);
  await s.cmd(a.deviceId, 'pause', { minutes: 5 });
  // What auth-extra's delete-account does: the auth user goes, data cascades.
  await s.as('postgres');
  await s.rows('delete from auth.users where id = $1', [p.id]);
  for (const t of ['public.partnerships where partner_id', 'public.partner_keys where user_id',
    'public.push_subscriptions where user_id', 'public.passkeys where user_id', 'private.stepup_grants where user_id']) {
    assert.equal((await s.rows(`select 1 from ${t} = $1`, [p.id])).length, 0, t);
  }
  assert.equal((await s.one('select issued_by from public.commands')).issued_by, null, 'commands stay, issuer cleared');
  await s.as(q);
  assert.equal((await s.rows("select kind from public.device_events where kind = 'partner_left'")).length, 1);
  // a device removing a partner logs partner_removed, not partner_left
  const r = await s.partner();
  await s.pair(a, r, 'Gran');
  await s.as(a);
  await s.rows('select public.device_remove_partner($1)', [r.id]);
  await s.as(q);
  assert.deepEqual((await s.rows("select kind from public.device_events where kind like 'partner_%' order by id")).map((x) => x.kind),
    ['partner_left', 'partner_removed']);
  // deleting the device itself doesn't trip over the trigger
  await s.as('postgres');
  await s.rows('delete from auth.users where id = $1', [a.id]);
});

// ------------------------------------------------------------------ S15

const SUMMARY = `select public.device_weekly_summary(current_date - 1, $1, 1, 2, 0, 1, 2, 9, 30) as ok`;

scenario('S15 weekly summary: device writes once per week, its partners read it, a push is queued', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p = await s.partner();
  await s.pair(a, p);
  await s.as(a);
  assert.equal((await s.one(SUMMARY, [3])).ok, true);
  assert.equal((await s.one(SUMMARY, [99])).ok, false, 'same week again is a no-op');
  await s.fails('select public.device_weekly_summary(current_date + 5, 1, 0, 0, 0, 0, 0, 0, 0)', [], /out of range/);
  await s.fails('select public.device_weekly_summary(current_date, -1, 0, 0, 0, 0, 0, 0, 0)', [], /check/);
  await s.fails('insert into public.weekly_summaries (device_id, week_end, blocks, sites, images, text_blocks, pauses, struggling, streak_days, best_days) values ($1, current_date, 0,0,0,0,0,0,0,0)', [a.deviceId], /permission denied/);
  await s.as(p);
  const rows = await s.rows('select blocks, streak_days, best_days, struggling from public.weekly_summaries');
  assert.deepEqual(rows, [{ blocks: 3, streak_days: 9, best_days: 30, struggling: 2 }]);
  await s.fails('select public.device_weekly_summary(current_date, 1, 0, 0, 0, 0, 0, 0, 0)', [], /not a device/);
  await s.as(b);
  assert.equal((await s.rows('select 1 from public.weekly_summaries')).length, 0, 'other devices see nothing');
  await s.as('postgres');
  const out = await s.rows("select kind, detail from private.push_outbox where device_id = $1", [a.deviceId]);
  assert.deepEqual(out, [{ kind: 'summary', detail: 'blocks=3,streak=9,struggling=2,wrong=0' }]);
});

scenario('S15 "I\'m struggling" events queue a gentle push; blocks still do not', async (s) => {
  const a = await s.device('A');
  const p = await s.partner();
  await s.pair(a, p);
  await s.as(a);
  const ev = "insert into public.device_events (device_id, kind, occurred_at) values ($1, $2, now())";
  await s.rows(ev, [a.deviceId, 'struggling']);
  await s.rows(ev, [a.deviceId, 'block']);
  await s.as('postgres');
  const out = await s.rows('select kind, event_kind from private.push_outbox where device_id = $1', [a.deviceId]);
  assert.deepEqual(out, [{ kind: 'struggling', event_kind: 'struggling' }]);
});

scenario('S15 device_set_mode: roles follow the mode, partners see the change', async (s) => {
  const a = await s.device('A', 'self');
  const p = await s.partner();
  await s.pair(a, p, 'Mum');
  await s.as(p);
  assert.equal((await s.one('select role from public.partnerships')).role, 'accountability');
  await s.as(a);
  await s.rows("select public.device_set_mode('parent')");
  await s.rows("select public.device_set_mode('parent')"); // no-op
  await s.fails("select public.device_set_mode('kid')", [], /self or parent/);
  await s.as(p);
  assert.equal((await s.one('select role from public.partnerships')).role, 'parent');
  assert.equal((await s.one('select mode from public.devices')).mode, 'parent');
  assert.deepEqual((await s.rows("select detail from public.device_events where kind = 'settings_changed'")).map((r) => r.detail), ['mode']);
  await s.fails("select public.device_set_mode('self')", [], /not a device/);
  await s.as(a);
  await s.rows("select public.device_set_mode('self')");
  await s.as(p);
  assert.equal((await s.one('select role from public.partnerships')).role, 'accountability');
});

// ------------------------------------------------------------------ S15b

const personOf = async (s, dev) => {
  await s.as('postgres');
  return (await s.one('select person_id from public.devices where id = $1', [dev.deviceId])).person_id;
};
const QINS = 'insert into public.quotes (person_id, partner_id, text, author) values ($1, $2, $3, $4) returning id';

scenario('S15b every device gets its own person; devices and partners see only theirs', async (s) => {
  const a = await s.device('Sam PC');
  const b = await s.device('Other');
  const p = await s.partner();
  const q = await s.partner();
  await s.pair(a, p, 'Mum');
  const pa = await personOf(s, a);
  const pb = await personOf(s, b);
  assert.notEqual(pa, pb);
  assert.equal((await s.one('select name from public.people where id = $1', [pa])).name, 'Sam PC');
  await s.as(a);
  assert.deepEqual((await s.rows('select id from public.people')).map((r) => r.id), [pa]);
  await s.fails("update public.people set name = 'x'", [], /permission denied/);
  await s.fails("insert into public.people (name) values ('x')", [], /permission denied/);
  await s.fails('delete from public.people', [], /permission denied/);
  await s.as(p);
  assert.deepEqual((await s.rows('select id from public.people')).map((r) => r.id), [pa]);
  await s.as(q);
  assert.equal((await s.rows('select id from public.people')).length, 0);
  await s.fails('select public.set_person_name($1, $2)', [pa, 'Sam'], /not one of your people/);
  await s.as(p);
  await s.rows('select public.set_person_name($1, $2)', [pa, ' Sam ']);
  await s.fails('select public.set_person_name($1, $2)', [pa, 'x'.repeat(41)], /check/);
  await s.fails('select public.set_person_name($1, $2)', [pb, 'Nope'], /not one of your people/);
  await s.as(a);
  assert.equal((await s.one('select name from public.people')).name, 'Sam');
  await s.fails('select public.set_person_name($1, $2)', [pa, 'x'], /not one of your people/);
});

scenario('S15b pairing a second PC to an existing person: all partners, all content, one name', async (s) => {
  const pc1 = await s.device('Sam desktop', 'parent');
  const pc2 = await s.device('Sam laptop', 'self');
  const mum = await s.partner();
  const dad = await s.partner();
  await s.pair(pc1, mum, 'Mum');
  await s.pair(pc1, dad, 'Dad');
  const sam = await personOf(s, pc1);
  await s.as(mum);
  await s.one(QINS, [sam, mum.id, 'You are loved.', 'Mum']);

  // Mum pairs the laptop to Sam (her typed name is ignored: one name per account).
  await s.as(pc2);
  const { code } = await s.one('select * from public.create_pairing_code()');
  const { content_rev: before } = (await s.one("select public.device_checkin('0.15.1') as c")).c;
  await s.as(mum);
  const { claim_pairing_code: got } = await s.one('select public.claim_pairing_code($1, $2, $3)', [code, 'Mother', sam]);
  assert.equal(got, pc2.deviceId);
  assert.equal(await personOf(s, pc2), sam);
  await s.as('postgres');
  assert.equal((await s.one('select count(*)::int as n from public.people where id <> $1 and name = $2', [sam, 'Sam laptop'])).n, 0, 'the empty person is gone');
  const rows = await s.rows('select partner_id, role, display_name from public.partnerships where device_id = $1 order by display_name', [pc2.deviceId]);
  assert.deepEqual(rows.map((r) => [r.display_name, r.role]), [['Dad', 'accountability'], ['Mum', 'accountability']], 'roles from the laptop\'s mode');

  // The laptop sees Sam's quotes and its nudge moved on.
  await s.as(pc2);
  assert.deepEqual((await s.rows('select text from public.quotes')).map((r) => r.text), ['You are loved.']);
  const c = (await s.one("select public.device_checkin('0.15.1') as c")).c;
  assert.equal(c.person_id, sam);
  assert.ok(Number(c.content_rev) > Number(before));
  assert.equal(c.partners.length, 2);
  // Dad sees the laptop too.
  await s.as(dad);
  assert.equal((await s.rows('select id from public.devices')).length, 2);
});

scenario('S15b a PC that already has partners stays with its person; strangers\' people are refused', async (s) => {
  const pc = await s.device('Shared');
  const other = await s.device('Other');
  const p1 = await s.partner();
  const p2 = await s.partner();
  await s.pair(pc, p1, 'Coach');
  await s.pair(other, p2, 'Friend');
  const mine = await personOf(s, pc);
  const theirs = await personOf(s, other);
  // p2 tries to pull the already-paired PC into their own person: it stays put.
  await s.as(pc);
  let { code } = await s.one('select * from public.create_pairing_code()');
  await s.as(p2);
  await s.one('select public.claim_pairing_code($1, $2, $3)', [code, 'Friend', theirs]);
  assert.equal(await personOf(s, pc), mine);
  // A fresh PC can't be put into a person you don't manage.
  const fresh = await s.device('Fresh');
  const p3 = await s.partner();
  await s.as(fresh);
  ({ code } = await s.one('select * from public.create_pairing_code()'));
  await s.as(p3);
  await s.fails('select public.claim_pairing_code($1, $2, $3)', [code, 'Friend', mine], /not one of your people/);
  // A new person can be named at pairing.
  await s.one('select public.claim_pairing_code($1, $2, null, $3)', [code, 'Friend', 'Alex']);
  await s.as('postgres');
  assert.equal((await s.one('select p.name from public.people p join public.devices d on d.person_id = p.id where d.id = $1', [fresh.deviceId])).name, 'Alex');
});

scenario('S15b 5 partners per person, counted across devices', async (s) => {
  const pc1 = await s.device('One');
  const ps = [];
  for (let i = 0; i < 5; i++) { ps.push(await s.partner()); await s.pair(pc1, ps[i], `P${i}`); }
  const pc2 = await s.device('Two');
  await s.as(pc2);
  const { code } = await s.one('select * from public.create_pairing_code()');
  const one = await personOf(s, pc1);
  await s.as(ps[0]);
  await s.one('select public.claim_pairing_code($1, $2, $3)', [code, 'x', one]);
  await s.as(pc2);
  const { code: c2 } = await s.one('select * from public.create_pairing_code()');
  const sixth = await s.partner();
  await s.as(sixth);
  await s.fails('select public.claim_pairing_code($1, $2)', [c2, 'Six'], /5 partners/);
});

scenario('S15b leaving or being removed from one PC leaves the person; quotes go, one partner_left', async (s) => {
  const pc1 = await s.device('One');
  const pc2 = await s.device('Two');
  const p = await s.partner();
  const other = await s.partner();
  await s.pair(pc1, p, 'Mum');
  await s.pair(pc1, other, 'Dad');
  const sam = await personOf(s, pc1);
  await s.as(pc2);
  let { code } = await s.one('select * from public.create_pairing_code()');
  await s.as(p);
  await s.one('select public.claim_pairing_code($1, $2, $3)', [code, 'Mum', sam]);
  await s.one(QINS, [sam, p.id, 'Hi', 'Mum']);
  // Leave from pc2 only: gone from both, quotes too, one partner_left.
  await s.rows('delete from public.partnerships where device_id = $1', [pc2.deviceId]);
  await s.as('postgres');
  assert.equal((await s.one('select count(*)::int as n from public.partnerships where partner_id = $1', [p.id])).n, 0);
  assert.equal((await s.one('select count(*)::int as n from public.quotes where partner_id = $1', [p.id])).n, 0);
  assert.equal((await s.one("select count(*)::int as n from public.device_events where kind = 'partner_left'")).n, 1);
  // The PC removing Dad removes him from the laptop as well.
  await s.as(pc1);
  await s.rows('select public.device_remove_partner($1)', [other.id]);
  await s.as('postgres');
  assert.equal((await s.one('select count(*)::int as n from public.partnerships where partner_id = $1', [other.id])).n, 0);
  assert.equal((await s.one("select count(*)::int as n from public.device_events where kind = 'partner_left'")).n, 1, 'no extra partner_left');
  // A deleted device keeps the person (and partners) for the other one.
  await s.pair(pc1, p, 'Mum');
  await s.as('postgres');
  await s.rows('delete from auth.users where id = $1', [pc1.id]);
  assert.equal(await personOf(s, pc2), sam);
  assert.equal((await s.one('select count(*)::int as n from public.partnerships where device_id = $1', [pc2.deviceId])).n, 1);
  await s.rows('delete from auth.users where id = $1', [pc2.id]);
  assert.equal((await s.one('select count(*)::int as n from public.people where id = $1', [sam])).n, 0, 'last device gone: person gone');
});

scenario('S15b quotes + verse picks belong to the person: write for your people only', async (s) => {
  const pc1 = await s.device('One');
  const pc2 = await s.device('Two');
  const stranger = await s.device('Else');
  const p = await s.partner();
  const p2 = await s.partner();
  await s.pair(pc1, p, 'Mum');
  await s.pair(stranger, p2, 'X');
  const sam = await personOf(s, pc1);
  await s.as(pc2);
  const { code } = await s.one('select * from public.create_pairing_code()');
  await s.as(p);
  await s.one('select public.claim_pairing_code($1, $2, $3)', [code, 'Mum', sam]);
  const strangerPerson = await personOf(s, stranger);
  await s.as(p);
  await s.one(QINS, [sam, p.id, 'Hold on.', 'Mum']);
  await s.fails(QINS, [strangerPerson, p.id, 'x', 'Mum'], /row-level security/);
  await s.as(p);
  await s.fails(QINS, [sam, p2.id, 'pretend', 'X'], /row-level security/);
  await s.fails('update public.quotes set person_id = $1', [sam], /permission denied/);
  // An older dashboard that still sends device_id lands on the person.
  await s.rows('insert into public.quotes (device_id, partner_id, text, author) values ($1, $2, $3, $4)', [pc2.deviceId, p.id, 'Old site', 'Mum']);
  // Verses: allowed once any of the person's PCs has them on.
  const vins = 'insert into public.verse_picks (person_id, partner_id, book, chapter, verse_start) values ($1, $2, $3, $4, $5)';
  await s.fails(vins, [sam, p.id, '1CO', 10, 13], /row-level security/);
  await s.as(pc2);
  await s.rows('update public.devices set verses_enabled = true');
  await s.as(p);
  await s.rows(vins, [sam, p.id, '1CO', 10, 13]);
  await s.fails(vins, [sam, p.id, '1CO', 10, 13], /unique|duplicate/);
  for (const dev of [pc1, pc2]) {
    await s.as(dev);
    assert.equal((await s.rows('select * from public.quotes')).length, 2);
    assert.equal((await s.rows('select * from public.verse_picks')).length, 1);
    assert.equal((await s.rows('select * from public.quotes where device_id is not null')).length, 0);
  }
  await s.as(stranger);
  assert.equal((await s.rows('select * from public.quotes')).length, 0);
  assert.equal((await s.rows('select * from public.verse_picks')).length, 0);
  await s.as(p2);
  assert.equal((await s.rows('select * from public.quotes')).length, 0);
});

scenario('S15b pack choice: partner or device sets it, keys checked, devices nudged', async (s) => {
  const pc = await s.device('One');
  const p = await s.partner();
  const q = await s.partner();
  await s.pair(pc, p, 'Mum');
  const sam = await personOf(s, pc);
  await s.as(pc);
  const rev0 = Number((await s.one('select content_rev from public.content_nudges')).content_rev);
  await s.as(p);
  await s.rows('select public.set_person_pack($1, false, $2)', [sam, ['0a1b2c3d', '0a1b2c3d', 'ffffffff']]);
  await s.fails('select public.set_person_pack($1, false, $2)', [sam, ['NOTAKEY!']], /check/);
  await s.fails('select public.set_person_pack($1, false, $2)', [sam, Array.from({ length: 1001 }, (_, i) => i.toString(16).padStart(8, '0'))], /check/);
  await s.as(q);
  await s.fails('select public.set_person_pack($1, true, $2)', [sam, []], /not one of your people/);
  await s.fails('select public.device_set_pack(true, $1)', [[]], /not a device/);
  await s.as(pc);
  const row = await s.one('select pack_off, pack_hidden from public.people');
  assert.deepEqual([row.pack_off, row.pack_hidden], [false, ['0a1b2c3d', 'ffffffff']]);
  assert.ok(Number((await s.one('select content_rev from public.content_nudges')).content_rev) > rev0);
  await s.rows('select public.device_set_pack(true, $1)', [[]]);
  await s.as(p);
  assert.equal((await s.one('select pack_off from public.people')).pack_off, true);
  // Nudges: a device sees only its own row; nobody writes them directly.
  await s.fails('update public.content_nudges set content_rev = 0', [], /permission denied/);
  assert.equal((await s.rows('select * from public.content_nudges')).length, 0);
});

scenario('S15b one partner name per account (set_my_name), used for new pairings', async (s) => {
  const a = await s.device('A');
  const b = await s.device('B');
  const p = await s.partner();
  await s.pair(a, p, 'Mum');
  await s.as(p);
  await s.rows('select public.set_my_name($1)', ['  Mother ']);
  await s.fails('select public.set_my_name($1)', [''], /1 to 40/);
  await s.fails('select public.set_my_name($1)', ['x'.repeat(41)], /1 to 40/);
  await s.as(b);
  const { code } = await s.one('select * from public.create_pairing_code()');
  await s.as(p);
  await s.one('select public.claim_pairing_code($1, $2)', [code, 'Typed something else']);
  const names = await s.rows('select distinct display_name from public.partnerships');
  assert.deepEqual(names.map((r) => r.display_name), ['Mother']);
  const anonU = await s.user({ anon: true });
  await s.as(anonU);
  await s.fails('select public.set_my_name($1)', ['x'], /sign in/);
});

scenario('S15b co-parent invite reaches all devices of the person', async (s) => {
  const pc1 = await s.device('One', 'parent');
  const pc2 = await s.device('Two', 'parent');
  const mum = await s.partner();
  const dad = await s.partner();
  await s.pair(pc1, mum, 'Mum');
  await s.as(pc2);
  const { code } = await s.one('select * from public.create_pairing_code()');
  const one = await personOf(s, pc1);
  await s.as(mum);
  await s.one('select public.claim_pairing_code($1, $2, $3)', [code, 'Mum', one]);
  await s.as(mum);
  const { code: inv } = await s.one('select * from public.create_partner_invite($1)', [[pc1.deviceId]]);
  await s.as(dad);
  await s.one('select public.claim_pairing_code($1, $2)', [inv, 'Dad']);
  assert.equal((await s.rows('select device_id from public.partnerships')).length, 2);
});

scenario('S15b rename a PC: only the partners and parents of its person; the PC hears the name', async (s) => {
  const pc1 = await s.device('Desktop', 'parent');
  const pc2 = await s.device('Laptop', 'parent');
  const other = await s.device('Not yours', 'self');
  const mum = await s.partner();
  const stranger = await s.partner();
  await s.pair(pc1, mum, 'Mum');
  await s.pair(other, stranger, 'S');
  // The laptop joins the same person: Mum may rename it too.
  await s.as(pc2);
  const { code } = await s.one('select * from public.create_pairing_code()');
  const sam = await personOf(s, pc1);
  await s.as(mum);
  await s.one('select public.claim_pairing_code($1, $2, $3)', [code, 'Mum', sam]);
  await s.rows('select public.set_device_name($1, $2)', [pc1.deviceId, '  Sam desktop ']);
  await s.rows('select public.set_device_name($1, $2)', [pc2.deviceId, 'Sam laptop']);
  await s.fails('select public.set_device_name($1, $2)', [other.deviceId, 'Mine now'], /not one of your devices/);
  await s.fails('select public.set_device_name($1, $2)', [pc1.deviceId, '  '], /1 to 40/);
  await s.fails('select public.set_device_name($1, $2)', [pc1.deviceId, 'x'.repeat(41)], /1 to 40/);
  // Mum can't write the column directly (only the PC may).
  await s.as(mum);
  await s.rows('update public.devices set name = $1 where id = $2', ['Sneaky', pc1.deviceId]);
  await s.as(stranger);
  await s.fails('select public.set_device_name($1, $2)', [pc1.deviceId, 'Hi'], /not one of your devices/);
  const anonU = await s.user({ anon: true });
  await s.as(anonU);
  await s.fails('select public.set_device_name($1, $2)', [pc1.deviceId, 'Hi'], /not one of your devices/);
  await s.as(pc1);
  assert.equal((await s.one("select public.device_checkin('0.1.1') as c")).c.name, 'Sam desktop');
  await s.as(pc2);
  assert.equal((await s.one("select public.device_checkin('0.1.1') as c")).c.name, 'Sam laptop');
});

// ---------------------------------------------------- S16d help improve

const IMPROVE = 'select public.submit_improve($1, $2::jsonb) as n';
const sample = (o = {}) => ({
  at_ms: Date.now(), app: 'chrome.exe', source: 'detector', category: 'explicit_image',
  score: 0.82, strictness: 'standard', wrong: true, ...o,
});

scenario('S16d improve samples: anyone may submit, nobody may read', async (s) => {
  const install = randomUUID();
  for (const who of [null, await s.device()]) {
    await s.as(who);
    assert.equal((await s.one(IMPROVE, [install, JSON.stringify([sample(), sample({ wrong: false, score: null })])])).n, 2);
    await s.fails('select * from public.improve_samples', [], /permission denied/);
    await s.fails("insert into public.improve_samples (install_id, at, app, source, category, strictness, wrong) values ($1, now(), 'x', 'ocr', 'explicit_text', 'standard', true)", [install], /permission denied/);
    await s.fails('delete from public.improve_samples', [], /permission denied/);
  }
  await s.as(await s.partner());
  await s.fails('select * from public.improve_samples', [], /permission denied/);
  await s.as('postgres');
  const rows = await s.rows('select app, source, wrong, score from public.improve_samples where install_id = $1', [install]);
  assert.equal(rows.length, 4);
});

scenario('S16d improve samples: fields are checked', async (s) => {
  await s.as(null);
  const id = randomUUID();
  const bad = [
    { app: 'Chrome.exe' }, { app: 'a/b' }, { app: 'x'.repeat(65) }, { app: '' }, { app: null },
    { source: 'screenshot' }, { category: 'other' }, { score: 1.5 }, { score: -0.1 },
    { strictness: 'max' }, { wrong: null },
  ];
  for (const b of bad) {
    await s.fails(IMPROVE, [id, JSON.stringify([sample(b)])]);
  }
  await s.fails(IMPROVE, [id, JSON.stringify({ not: 'an array' })], /bad batch/);
  await s.fails(IMPROVE, [null, '[]'], /bad batch/);
  await s.fails(IMPROVE, [id, JSON.stringify(Array.from({ length: 51 }, () => sample()))], /at most 50/);
  assert.equal((await s.one(IMPROVE, [id, '[]'])).n, 0);
  // A clock far off is pulled into the last 7 days.
  await s.one(IMPROVE, [id, JSON.stringify([sample({ at_ms: 0 }), sample({ at_ms: Date.now() + 864e8 })])]);
  await s.as('postgres');
  const { ok } = await s.one(`select bool_and(at <= now() and at >= now() - interval '7 days') as ok
    from public.improve_samples where install_id = $1`, [id]);
  assert.equal(ok, true);
});

scenario('S16d improve samples: 200 per install per hour', async (s) => {
  await s.as(null);
  const id = randomUUID();
  const fifty = JSON.stringify(Array.from({ length: 50 }, () => sample()));
  for (let i = 0; i < 4; i++) await s.one(IMPROVE, [id, fifty]);
  const e = await s.fails(IMPROVE, [id, JSON.stringify([sample()])], /too many/);
  assert.equal(e.code, 'PT429');
  // Another install isn't affected.
  assert.equal((await s.one(IMPROVE, [randomUUID(), JSON.stringify([sample()])])).n, 1);
});

// ----------------------------------------------------------------- S17c

scenario('S17c "This is wrong": tell pushes (burst when 2+ in 10 min), ask only counts', async (s) => {
  const a = await s.device('A');
  const p = await s.partner();
  await s.pair(a, p);
  await s.as(a);
  const ev = `insert into public.device_events (device_id, kind, detail, app_name, count, occurred_at)
              values ($1, 'marked_wrong', $2, $3, $4, now() - ($5 || ' minutes')::interval)`;
  await s.rows(ev, [a.deviceId, 'tell', 'chrome.exe', 1, '30']);
  await s.rows(ev, [a.deviceId, 'tell', 'Discord, beta', 2, '3']);
  await s.rows(ev, [a.deviceId, 'ask', 'chrome.exe', 3, '1']);
  await s.fails(ev, [a.deviceId, 'tell', 'C:/x.exe', 1, '0'], /check/);
  await s.as('postgres');
  const out = await s.rows("select kind, detail from private.push_outbox where device_id = $1 order by id", [a.deviceId]);
  assert.deepEqual(out, [
    { kind: 'wrong', detail: '1,one,chrome.exe' },
    { kind: 'wrong', detail: '2,one,Discord, beta' },
  ], 'the 30-minute-old one is not in the same 10 minutes; ask makes no wrong push');
  await s.as(a);
  await s.rows(ev, [a.deviceId, 'tell', 'chrome.exe', 3, '0']);
  await s.as('postgres');
  const last = await s.one("select detail from private.push_outbox where device_id = $1 order by id desc limit 1", [a.deviceId]);
  assert.equal(last.detail, '3,burst,chrome.exe');
  // partners see the events, counts and app names only
  await s.as(p);
  assert.equal((await s.rows("select 1 from public.device_events where kind = 'marked_wrong'")).length, 4);
});

scenario('set_allow_youtube is a signed partner command; the device can\'t send it to itself', async (s) => {
  const a = await s.device('A');
  const p = await s.partner();
  const q = await s.partner();
  await s.pair(a, p);
  await s.ready(p);
  const c = await s.cmd(a.deviceId, 'set_allow_youtube', { allow: true });
  assert.equal(c.kind, 'set_allow_youtube');
  await s.ready(q);
  await s.cmdFails(a.deviceId, 'set_allow_youtube', { allow: true }, /not a partner/);
  await s.as(a);
  await s.cmdFails(a.deviceId, 'set_allow_youtube', { allow: true }, /not a partner/);
});

scenario('ask to update: the event holds a version and pushes; only a partner can approve', async (s) => {
  const a = await s.device('A');
  const p = await s.partner();
  await s.pair(a, p);
  await s.ready(p);
  await s.as(a);
  const ADD = "insert into public.device_events (device_id, kind, detail, occurred_at) values ($1, $2, $3, now())";
  await s.rows(ADD, [a.deviceId, 'update_requested', '1.2.3']);
  await s.fails(ADD, [a.deviceId, 'update_requested', 'anything'], /check/);
  await s.fails(ADD, [a.deviceId, 'settings_changed', '1.2.3'], /check/);
  await s.cmdFails(a.deviceId, 'approve_update', { version: '1.2.3' }, /not a partner/);
  await s.as(p);
  assert.equal((await s.cmd(a.deviceId, 'approve_update', { version: '1.2.3' })).kind, 'approve_update');
  await s.as('postgres');
  assert.deepEqual(await s.rows("select detail from private.push_outbox where kind = 'update'"), [{ detail: '1.2.3' }]);
});

scenario('S17c set_wrong_policy is a signed partner command; weekly summary counts uses', async (s) => {
  const a = await s.device('A');
  const p = await s.partner();
  const q = await s.partner();
  await s.pair(a, p);
  await s.ready(p);
  const c = await s.cmd(a.deviceId, 'set_wrong_policy', { wait_secs: 30, daily_limit: 3, ask: true });
  assert.equal(c.kind, 'set_wrong_policy');
  await s.ready(q);
  await s.cmdFails(a.deviceId, 'set_wrong_policy', { wait_secs: 30, daily_limit: 3, ask: true }, /not a partner/);
  await s.as(p);
  await s.cmdFails(a.deviceId, 'wipe_disk', {}, /check/);
  await s.as(a);
  // ten arguments (S17c device) and nine (older devices) both work
  assert.equal((await s.one('select public.device_weekly_summary(current_date - 1, 4, 0, 0, 0, 0, 0, 2, 2, 5) as ok')).ok, true);
  assert.equal((await s.one('select public.device_weekly_summary(current_date - 2, 1, 0, 0, 0, 0, 0, 2, 2) as ok')).ok, true);
  await s.fails('select public.device_weekly_summary(current_date - 3, 1, 0, 0, 0, 0, 0, 2, 2, -1)', [], /check/);
  await s.as(p);
  const rows = await s.rows('select wrong from public.weekly_summaries order by week_end desc');
  assert.deepEqual(rows, [{ wrong: 5 }, { wrong: 0 }]);
  await s.as('postgres');
  const out = await s.rows("select detail from private.push_outbox where device_id = $1 and kind = 'summary' order by id", [a.deviceId]);
  assert.deepEqual(out.map((r) => r.detail), ['blocks=4,streak=2,struggling=0,wrong=5', 'blocks=1,streak=2,struggling=0,wrong=0']);
});

// ------------------------------------------- site stats + reviews (site)

scenario('visit and download counters: anyone counts, only known pages and real versions', async (s) => {
  await s.as(null);
  assert.equal((await s.one("select public.count_visit('/') as ok")).ok, true);
  assert.equal((await s.one("select public.count_visit('/') as ok")).ok, true);
  assert.equal((await s.one("select public.count_visit('/reviews') as ok")).ok, true);
  assert.equal((await s.one("select public.count_visit('/wp-admin') as ok")).ok, false);
  assert.equal((await s.one("select public.count_download('windows', '1.0.0') as ok")).ok, true);
  assert.equal((await s.one("select public.count_download('linux', '1.0.0') as ok")).ok, false);
  assert.equal((await s.one("select public.count_download('mac', 'latest') as ok")).ok, false);
  await s.fails('select * from private.page_views', [], /permission denied/);
  await s.as('postgres');
  const v = await s.rows('select path, n from private.page_views order by path');
  assert.deepEqual(v.map((r) => [r.path, r.n]), [['/', 2], ['/reviews', 1]]);
});

scenario('reviews: only the service role stores them; anyone reads public, not hidden ones', async (s) => {
  await s.as(null);
  await s.fails("select public.submit_review(5, 'great', null, true)", [], /permission denied/);
  const u = await s.user();
  await s.as(u);
  await s.fails("select public.submit_review(5, 'great', null, true)", [], /permission denied/);

  await s.as('service');
  await s.fails("select public.submit_review(6, 'x', null, true)", [], /stars/);
  await s.fails("select public.submit_review(3, '   ', null, true)", [], /1 to 1000/);
  await s.fails('select public.submit_review(3, $1, null, true)', ['x'.repeat(1001)], /1 to 1000/);
  const pub = (await s.one("select public.submit_review(5, '  Really   helps. ', '  Sam ', true) as id")).id;
  await s.one("select public.submit_review(2, 'just for you', '', false) as id");
  await s.one('select public.mark_review_emailed($1)', [pub]);

  await s.as(null);
  const shown = await s.rows('select * from public.public_reviews()');
  assert.equal(shown.length, 1);
  assert.equal(shown[0].body, 'Really helps.');
  assert.equal(shown[0].name, 'Sam');
  assert.equal(shown[0].id, undefined);
  await s.fails('select * from private.reviews', [], /permission denied/);
});

scenario('reviews: the hourly cap stops a flood', async (s) => {
  await s.as('service');
  for (let i = 0; i < 30; i++) await s.one("select public.submit_review(4, 'ok', null, false)");
  await s.fails("select public.submit_review(4, 'ok', null, false)", [], /busy/);
});

scenario('owner: only a listed owner sees stats and every review and hides public ones', async (s) => {
  const owner = await s.user();
  const other = await s.user();
  const dev = await s.device();
  await s.as('postgres');
  await s.rows('insert into private.site_owners (user_id) values ($1)', [owner.id]);
  await s.as('service');
  const id = (await s.one("select public.submit_review(1, 'bad', null, true) as id")).id;
  await s.one("select public.submit_review(5, 'secret', null, false)");
  await s.as(null);
  await s.one("select public.count_visit('/download')");
  await s.one("select public.count_download('mac', '1.0.0')");

  for (const who of [other, dev]) {
    await s.as(who);
    assert.equal((await s.one('select public.am_site_owner() as ok')).ok, false);
    await s.fails('select public.owner_site_stats()', [], /owner only/);
    await s.fails('select * from public.owner_reviews()', [], /owner only/);
    await s.fails('select public.owner_set_review_hidden($1, true)', [id], /owner only/);
  }
  await s.as(null);
  await s.fails('select public.am_site_owner()', [], /permission denied/);
  await s.fails('select public.owner_site_stats()', [], /permission denied/);

  await s.as(owner);
  assert.equal((await s.one('select public.am_site_owner() as ok')).ok, true);
  const st = (await s.one('select public.owner_site_stats() as s')).s;
  assert.deepEqual(st.visits.map((r) => [r[1], r[2]]), [['/download', 1]]);
  assert.deepEqual(st.downloads.map((r) => [r[1], r[2], r[3]]), [['mac', '1.0.0', 1]]);
  const all = await s.rows('select * from public.owner_reviews()');
  assert.equal(all.length, 2);
  assert.equal((await s.rows('select * from public.public_reviews()')).length, 1);
  await s.one('select public.owner_set_review_hidden($1, true)', [id]);
  assert.equal((await s.rows('select * from public.public_reviews()')).length, 0);
  await s.one('select public.owner_set_review_hidden($1, false)', [id]);
  assert.equal((await s.rows('select * from public.public_reviews()')).length, 1);
});
