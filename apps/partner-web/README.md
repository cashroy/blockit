# apps/partner-web: website + partner dashboard (S14)

Static, phone-friendly PWA for Cloudflare Pages. No framework: plain ES modules bundled by esbuild into `dist/`.

- `/` landing page, `/app/` the dashboard (hash routes).
- Accounts: Supabase email + password; optional **passkeys** (Face ID / Touch ID / fingerprint / Windows Hello) through the `auth-extra` Edge Function; a one-time **recovery code** (only its SHA-256 is stored); 5 wrong passwords in 15 min lock sign-in on that phone (server limits: Supabase Auth per IP, passkeys + recovery codes per key in `auth-extra`).
- Dashboard: pair with a code, devices with status and activity, unblock requests, pause/resume, strictness, allow an app/site, uninstall token and password reset (made on the phone, only an Argon2id hash is sent), card quotes, Bible verse picks (references from `data/verses/index.json`), Self/Parent wording (device mode; before pairing, the account's own choice at sign-up: parent or accountability partner), leave a device.
- PWA: manifest, service worker (app shell only, never Supabase), offline queue (`src/queue.js`, sent in order when back online).
- House style: `design/theme.css` (copied at build) + `src/app.css`.

The site address and Supabase keys come from `src/site.gen.js`, generated from `config/site.json` + `supabase/project.json` by `tools/site-config.mjs`. Hosting, email and moving the address: `docs/SITE.md`.

```powershell
npm install; npm test; npm run build; npm run serve   # http://localhost:8788
```
