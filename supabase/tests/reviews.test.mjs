// Edge Function `reviews` (handler.ts) with a fake database, Turnstile and Resend.

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { handle, emailFor } from '../functions/reviews/handler.ts';

const SITE = 'https://blockit.example';

function setup(over = {}) {
  const calls = { rpc: [], fetch: [] };
  const deps = {
    origins: [SITE, 'http://localhost:8788'],
    rpc: async (name, args) => {
      calls.rpc.push([name, args]);
      if (name === 'submit_review') {
        if (over.busy) throw new Error('busy: too many reviews this hour');
        return 'id-1';
      }
      return null;
    },
    fetch: async (url, init) => {
      calls.fetch.push([url, JSON.parse(init.body), init.headers]);
      if (url.includes('turnstile')) return new Response(JSON.stringify({ success: over.turnstileOk ?? true }));
      return new Response('{}', { status: over.resendStatus ?? 200 });
    },
    turnstileSecret: null,
    resendKey: 're_test',
    ownerEmail: 'owner@example.invalid',
    sender: 'blockit@example.invalid',
    siteUrl: SITE,
    ...over.deps,
  };
  return { calls, deps };
}

const post = (body, origin = SITE) =>
  new Request('https://fn.example/reviews', {
    method: 'POST',
    headers: { origin, 'content-type': 'application/json' },
    body: JSON.stringify(body),
  });

const good = { stars: 4, body: ' Helps a lot. ', name: ' Sam ', public: true, ms: 20_000 };

test('a review is stored, emailed to the owner and marked emailed', async () => {
  const { calls, deps } = setup();
  const r = await handle(post(good), deps);
  assert.equal(r.status, 200);
  assert.equal(r.headers.get('access-control-allow-origin'), SITE);
  assert.deepEqual(calls.rpc[0], ['submit_review', { p_stars: 4, p_body: 'Helps a lot.', p_name: 'Sam', p_public: true }]);
  const [url, mail, headers] = calls.fetch[0];
  assert.equal(url, 'https://api.resend.com/emails');
  assert.deepEqual(mail.to, ['owner@example.invalid']);
  assert.equal(mail.from, 'block it. <blockit@example.invalid>');
  assert.match(mail.subject, /★★★★☆ \(public\)/);
  assert.match(mail.text, /Helps a lot\.\n\nFrom: Sam\nPublic/);
  assert.equal(headers.authorization, 'Bearer re_test');
  assert.deepEqual(calls.rpc[1], ['mark_review_emailed', { p_id: 'id-1' }]);
});

test('private review without a name; email failure keeps the review', async () => {
  const { calls, deps } = setup({ resendStatus: 500 });
  const r = await handle(post({ stars: 2, body: 'meh', public: false, ms: 9000 }), deps);
  assert.equal(r.status, 200);
  assert.equal(calls.rpc[0][1].p_name, null);
  assert.equal(calls.rpc[0][1].p_public, false);
  assert.equal(calls.rpc.length, 1, 'not marked emailed');
  assert.match(emailFor({ stars: 2, body: 'meh', name: null, isPublic: false }, SITE).text, /No name given\nPrivate/);
});

test('honeypot and instant sends look fine but store nothing', async () => {
  for (const b of [{ ...good, website: 'http://spam' }, { ...good, ms: 400 }]) {
    const { calls, deps } = setup();
    const r = await handle(post(b), deps);
    assert.equal(r.status, 200);
    assert.equal(calls.rpc.length, 0);
    assert.equal(calls.fetch.length, 0);
  }
});

test('bad input, other sites and other methods are refused', async () => {
  const { calls, deps } = setup();
  for (const b of [{ ...good, stars: 0 }, { ...good, stars: 6 }, { ...good, stars: 2.5 }, { ...good, body: '  ' },
    { ...good, body: 'x'.repeat(1001) }, { ...good, name: 'n'.repeat(41) }]) {
    assert.equal((await handle(post(b), deps)).status, 400, JSON.stringify(b).slice(0, 60));
  }
  assert.equal((await handle(post(good, 'https://evil.example'), deps)).status, 403);
  assert.equal((await handle(new Request('https://fn.example/reviews', { headers: { origin: SITE } }), deps)).status, 405);
  const pre = await handle(new Request('https://fn.example/reviews', { method: 'OPTIONS', headers: { origin: SITE } }), deps);
  assert.equal(pre.status, 204);
  assert.match(pre.headers.get('access-control-allow-headers'), /apikey/);
  assert.equal(calls.rpc.length, 0);
});

test('Turnstile: needed once its secret is set, checked without an IP', async () => {
  const deps1 = setup({ deps: { turnstileSecret: 'ts' } });
  assert.equal((await handle(post(good), deps1.deps)).status, 400, 'no token');
  const bad = setup({ turnstileOk: false, deps: { turnstileSecret: 'ts' } });
  assert.equal((await handle(post({ ...good, token: 't' }), bad.deps)).status, 400);
  assert.equal(bad.calls.rpc.length, 0);
  const ok = setup({ deps: { turnstileSecret: 'ts' } });
  assert.equal((await handle(post({ ...good, token: 't' }), ok.deps)).status, 200);
  assert.deepEqual(ok.calls.fetch[0][1], { secret: 'ts', response: 't' });
  assert.equal(ok.calls.rpc[0][0], 'submit_review');
});

test('the hourly cap answers 429', async () => {
  const { deps } = setup({ busy: true });
  assert.equal((await handle(post(good), deps)).status, 429);
});
