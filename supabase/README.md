# block it. backend (Supabase)

Schema, RLS and RPCs live in `migrations/` (applied in name order). Design: `docs/ARCHITECTURE.md` "Supabase schema (S12)".

## Tests (no Docker, no account)

```powershell
cd supabase\tests; npm install; npm test
```

Runs every migration on **PGlite** (real Postgres 17 in WASM, in memory) with `tests/shim/supabase_auth_shim.sql` standing in for Supabase's `auth` schema and roles, then the RLS/RPC scenarios (`rls.test.mjs`, each in a rolled-back transaction) and the S14 passkey/recovery tests (`passkey.test.mjs`: the real `functions/auth-extra/handler.ts` + `@simplewebauthn/server` against a software authenticator).

Against a real local Supabase instead (needs Docker Desktop; not installed yet):

```powershell
npx supabase@3.1.0 start
$env:DATABASE_URL = "postgresql://postgres:postgres@127.0.0.1:54322/postgres"; npm test --prefix supabase\tests
```

## The hosted project (linked 2026-11-28, S13)

`blockit`, ref `xpjfgvqxryvtzpinhrbs`, West Europe (London), **free plan**, org `cashroy`. Public values are in `project.json` (URL + publishable key; also compiled into `blockit-cloud`). The service-role key and the database password stay in the dashboard / the owner's password manager, never in the repo.

- Auth: Anonymous sign-ins **on** (devices), Email on (partners). Turn on CAPTCHA for anonymous sign-ins if abuse ever shows up (rate limit is 30/hour/IP).
- pg_cron job `blockit-tamper-sweep` (every 5 min) and the `supabase_realtime` publication (commands, partnerships) are created by migration `…04_s13_sync.sql`.

**Push migrations** (no DB password needed: the CLI makes a temporary login role):

```powershell
npx.cmd supabase@3.1.0 login        # once per machine, in a real terminal (asks for a code from the browser)
npx.cmd supabase@3.1.0 link --project-ref xpjfgvqxryvtzpinhrbs
npx.cmd supabase@3.1.0 db push --remote
```

**Tests against the hosted DB** (all rolled back): get a temporary login role from the Management API (`POST /v1/projects/<ref>/cli/login-role`, with the CLI's token), then

```powershell
$env:NODE_EXTRA_CA_CERTS = "<path>\prod-ca-2021.crt"   # Supabase Root 2021 CA (dashboard > Database > SSL)
$env:DATABASE_URL = "postgresql://cli_login_postgres.<ref>:<temp password>@aws-1-eu-west-2.pooler.supabase.com:5432/postgres?sslmode=require"
$env:DB_BASE_ROLE = "postgres"
npm test --prefix supabase	ests
```

The anon/publishable key may ship in the app and website (RLS does the guarding). The **service-role key** never leaves Supabase.

## Edge Function `push-send` (S14b)

Drains `private.push_outbox` (filled by triggers on alert events and unblock requests, woken by pg_net, caught up by the `blockit-push-catchup` cron every minute) and sends Web Push (RFC 8291 + VAPID) to the partners' subscriptions. Needs the function secret `VAPID_PRIVATE_KEY` (`node tools/vapid-keys.mjs`); the public key is in `config/site.json`. Tests: `tests/push.test.mjs`.

## Edge Function `auth-extra` (S14)

Passkey sign-in and recovery codes for partner accounts: `functions/auth-extra` (logic in `handler.ts`). Allowed origins come from `config/site.json` via `functions/_shared/site.gen.ts`. Deploy (owner OK first; the CLI asks for `--yes` in agent runs):

```powershell
npx.cmd supabase@3.1.0 functions deploy auth-extra --no-verify-jwt --use-api --yes
```

## Edge Function `reviews` (site reviews, 2026-12-19)

Takes a review from the site's /reviews page: spam checks (honeypot, minimum form time, optional Turnstile, DB cap of 30 an hour), `private.submit_review`, then an email to the owner through Resend (`mark_review_emailed` on success). Logic in `functions/reviews/handler.ts`, tests in `tests/reviews.test.mjs`. Secrets (owner OK first, never in the repo): `OWNER_EMAIL` (where reviews go), `RESEND_API_KEY` (a key allowed to send from the site's domain), optional `TURNSTILE_SECRET`. Deploy:

```powershell
npx.cmd supabase@3.1.0 functions deploy reviews --no-verify-jwt --use-api --yes
```

The stats and owner RPCs (`owner_site_stats`, `owner_reviews`, `owner_set_review_hidden`, `am_site_owner`) check `private.site_owners`, filled by hand (see `docs/SITE.md`).
