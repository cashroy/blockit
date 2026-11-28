# block it. backend (Supabase)

Schema, RLS and RPCs live in `migrations/` (applied in name order). Design: `docs/ARCHITECTURE.md` "Supabase schema (S12)".

## Tests (no Docker, no account)

```powershell
cd supabase\tests; npm install; npm test
```

Runs every migration on **PGlite** (real Postgres 17 in WASM, in memory) with `tests/shim/supabase_auth_shim.sql` standing in for Supabase's `auth` schema and roles, then 22 RLS/RPC scenarios, each in a rolled-back transaction.

Against a real local Supabase instead (needs Docker Desktop; not installed yet):

```powershell
npx supabase@3.1.0 start
$env:DATABASE_URL = "postgresql://postgres:postgres@127.0.0.1:54322/postgres"; npm test --prefix supabase\tests
```

## Linking a real project (owner step, free tier)

Not done yet: needs the owner's sign-in. Nothing here costs money on the free plan.

1. Create a free project at supabase.com (region near you). Keep the database password.
2. Auth → Sign In / Providers: turn on **Anonymous sign-ins** (devices use them) and Email. Turn on CAPTCHA protection for anonymous sign-ins if abuse ever shows up.
3. `npx supabase@3.1.0 login`, then `npx supabase@3.1.0 link --project-ref <ref>`, then `npx supabase@3.1.0 db push`.
4. Optional check against the real DB: `$env:DATABASE_URL = "<session pooler URL>"; npm test --prefix supabase\tests` (all rolled back).

The **anon key** may ship in the app and website (RLS does the guarding). The **service-role key** never leaves Supabase.
