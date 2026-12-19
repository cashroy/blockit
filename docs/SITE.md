# The website: address, hosting, email

The site (`apps/partner-web`) is static files on **Cloudflare Pages**; accounts and data are the hosted Supabase project `blockit`; auth email goes through **Resend**. All free tiers.

**The address lives in one place: `config/site.json`.** `node tools/site-config.mjs` copies it into the website, the `auth-extra` Edge Function (passkey origins) and the desktop app (the pairing hint). `--check` fails if any copy is stale (the tests and the build run it).

| key | meaning |
|---|---|
| `site_url` | where the site is served now (bare `https://host`) |
| `planned_site_url` | the dpdns address we're moving to (documentation only) |
| `previous_site_urls` | old addresses: the pages there send visitors to `site_url` |
| `dev_origins` | `http://localhost:8788` (`npm run serve`) |
| `email_confirmations` | `true` once Resend is set up (shows "email me a reset link"; signup asks to confirm) |
| `google_sign_in` | `true` once the Google provider is on in Supabase (shows "Continue with Google") |
| `pages_project` | the Cloudflare Pages project name |

**Today (2026-12-01):** live at **`https://blockit.cashroy.uk`** (owner's own domain, bought at Cloudflare; Pages custom domain on `blockit-app`). `https://blockit.dpdns.org` and `https://blockit-app.pages.dev` are previous addresses that forward there. Before that (2026-11-30) it was at `https://blockit.dpdns.org` (DigitalPlat free domain, Cloudflare DNS zone on the Free plan, nameservers `brady`/`penny.ns.cloudflare.com`, Pages custom domain on project `blockit-app`); `https://blockit-app.pages.dev` is a previous address that forwards there. Email is **on** since 2026-12-01: sent from `blockit@cashroy.uk` through Resend, sign-ups confirm their address, "Email me a reset link" plus recovery codes. (`blockit.pages.dev` is taken by someone else.)

## Build and test

```powershell
cd apps\partner-web; npm install; npm test; npm run build   # -> dist\
npm run serve                                               # http://localhost:8788
cd ..\..\supabase\tests; npm install; npm test              # RLS + passkey tests (PGlite)
```

## Deploying (owner OK each time)

1. **Edge Function** (after any change to `supabase/functions` or to the site address):
   `npx.cmd supabase@3.1.0 functions deploy auth-extra --no-verify-jwt --use-api --yes`
   (`--no-verify-jwt`: sign-in happens before there is a session; the function checks the JWT itself where needed.)
   S14b added `push-send` (same flags): `npx.cmd supabase@3.1.0 functions deploy push-send --no-verify-jwt --use-api --yes`. Its secret `VAPID_PRIVATE_KEY` was set once by `node tools/vapid-keys.mjs --yes` (2026-12-01); only rerun it with `--replace` to change keys (every partner then turns notifications on again).
2. **Website**: only `apps/partner-web/dist` goes up, never the repo. From `apps\partner-web`, after `npm run build`:
   `npx.cmd wrangler@4.162.0 pages deploy dist --project-name blockit-app --branch main --commit-dirty=true`
   Wrangler is logged in on the desktop PC (`wrangler login` in a real terminal; the Surface needs its own). Don't add a `wrangler.jsonc` and don't run `pages project create` again: newer wrangler turns that into a Workers deploy unless `--force` is given (that happened once on 2026-11-30; the stray Worker was deleted).

## Public pages (S22)

`index.html`, `download.html`, `privacy.html`, `support.html` and the phone pages use `src/site.css` (design rules in `docs/DESIGN.md`) (public pages only) on top of `theme.css`, and icons from `public/glyphs.svg` (`<use href="/glyphs.svg#pc">`). **On every release** update the MSI link, version and size in the hero and the Windows row of `download.html` (keep both hrefs equal, a test checks it), and the Chromebook row for a new extension zip. **Buy me a coffee:** the address is `BMC_URL` in `src/support-config.js` and is also written in every footer and the /support button (a test checks they all match). **Caching:** `build.mjs` stamps `?v=<build>` on the CSS/JS links of the public pages in `dist/`; keep source links plain (`href="/site.css"`). Platform logos: Windows and Chrome use our own glyphs, since Microsoft and Google need permission for theirs (see HISTORY S22). **Mac uses the real Apple logo by owner decision (2026-12-16)**, though Apple's guidelines for third parties say not to use it: official shape (symbol `apple` in `glyphs.svg`, from the simple-icons package), one colour (ink), unaltered, never bigger than our own name; the footer says Apple and the Apple logo are Apple's trademarks. Remove it if Apple asks.

## Visits, downloads and reviews (owner request 2026-12-19)

- **Counting:** `src/track.js` (imported by every public page and `/app/`) calls `count_visit(path)` once per page per browser tab (sessionStorage), and `count_download(platform, version)` when a GitHub release-asset link is clicked. Only on the live host (`host` in `config/site.json`), never on localhost or `/stats`. No cookies, no IP, nothing per visitor: one number per page (or platform + version) per UTC day. Counted paths are listed in `private.counted_path` (migration 16); a new page needs a line there and in `track.js`.
- **/stats** (owner only, `noindex`, linked from nowhere, not in the service worker): visits (today, 7 / 30 days, all time, per page), downloads (GitHub's `download_count` per release asset, fetched by the owner's browser; site clicks; web app visits) and every review with Hide/Show. **Sign in:** sign in on `/app/` with the owner's partner account, then open `/stats`. Once only, add that account in the Supabase SQL editor (the email stays out of the repo):
  `insert into private.site_owners (user_id) select id from auth.users where email = '<owner email>';`
- **/reviews:** 1–5 stars, text (≤ 1000), optional name (≤ 40), public or private (no default). Posted to the `reviews` Edge Function, which checks spam (honeypot field, ≥ 3 s on the form, at most 30 reviews an hour in the DB, Cloudflare Turnstile if set up), stores the review and emails it to the owner through Resend. No email address is asked for. Public, not hidden reviews show on the page.
- **Star on GitHub:** a pill button in every footer, an inline note on /download once a download starts, and one in the /reviews thank-you box (no popups). `src/star.js` shows the live count from `api.github.com/repos/cashroy/blockit` (no token, cached 6 h in localStorage, hidden at 0).
- **Turnstile (optional, free):** make a widget for `blockit.cashroy.uk` in Cloudflare → Turnstile, put the site key in `turnstileSiteKey` in `config/site.json` (then `node tools/site-config.mjs`, rebuild), and set the secret with `supabase secrets set TURNSTILE_SECRET=...`. Without both, the other checks still run. The CSP already allows `challenges.cloudflare.com`.

## Step by step: free dpdns domain + email (owner)

You type every password and key yourself. Nothing secret goes in the repo or in chat.

**A. Domain (DigitalPlat FreeDomain)**
1. Sign up at `https://dash.domain.digitalplat.org`, register `blockit.dpdns.org` (or the closest free name; tell Claude which).
2. Leave the nameservers for now: Cloudflare gives you two in step B.

**B. Cloudflare (DNS + Pages)**
1. Sign up at `https://dash.cloudflare.com` (free plan). "Add a domain" → `blockit.dpdns.org` → Free.
2. Cloudflare shows two nameservers (`xxx.ns.cloudflare.com`). Paste both into the domain at DigitalPlat. Wait until Cloudflare says the domain is **Active** (minutes to a day).
3. Workers & Pages → Create → Pages → **Upload assets** → project name `blockit-app` → upload `apps\partner-web\dist` (or let Claude run wrangler after you log in).
4. The project → Custom domains → add `blockit.dpdns.org`.

**C. Resend (auth email, 100/day free)**
> **Done (2026-12-01):** Resend refuses `dpdns.org` names ("We don't allow free public domains"), so mail is sent from the owner's own domain **`cashroy.uk`** (bought at Cloudflare): Resend domain `cashroy.uk`, region eu-west-1, **Verified**; Cloudflare DNS (DNS only): TXT `resend._domainkey`, CNAME `send` -> `send.forge.rmta.net`, CNAME `rsend` -> `rsend-euw1.forge.rmta.net`, TXT `_dmarc` = `v=DMARC1; p=none;`. Supabase custom SMTP on (sender `blockit@cashroy.uk`, name `block it.`, `smtp.resend.com:465`, user `resend`, key pasted by the owner), email rate limit 10/h. The steps below are the original plan, kept for reference.

1. Sign up at `https://resend.com`. Domains → Add `mail.blockit.dpdns.org`, region closest to London (eu-west-1).
2. Resend lists DNS records (MX, SPF TXT, DKIM TXT). Add each in Cloudflare DNS as **DNS only** (grey cloud). Also add TXT `_dmarc.mail.blockit.dpdns.org` = `v=DMARC1; p=none;`. Click Verify in Resend.
3. API Keys → create one with **Sending access** for that domain. Copy it straight into Supabase (next step); don't save it anywhere else.

**D. Supabase (dashboard → project `blockit` → Authentication)**
1. **Emails → SMTP Settings**: enable custom SMTP. Host `smtp.resend.com`, port `465`, username `resend`, password = the Resend key, sender `blockit@cashroy.uk`, sender name `block it.`
2. **Rate Limits**: "emails sent per hour" = `10` (stays under Resend's 100/day).
3. **URL Configuration**: Site URL `https://blockit.dpdns.org`; Redirect URLs `https://blockit.dpdns.org/**` and `http://localhost:8788/**`.
4. **Sign In / Providers → Email**: "Confirm email" **on**; minimum password length `10`.

**E. Tell Claude it's done.** Claude then sets `site_url` and `email_confirmations: true` in `config/site.json`, runs `node tools/site-config.mjs`, rebuilds, and (with your OK) redeploys the function and the site.

**F. "Continue with Google" (free; optional, any time)**
1. `https://console.cloud.google.com` → create a project `block it`.
2. **Google Auth Platform → Branding** (the consent screen): app name `block it.`, your support email, app home page = the site address. Audience: **External**. Data access (scopes): only `openid`, `.../auth/userinfo.email`, `.../auth/userinfo.profile` (basic scopes need no Google review). Don't upload a logo (that triggers review). Then **Publish app** (in "Testing" only listed test users can sign in).
3. **Clients → Create client → Web application**, name `block it. web`.
   - Authorized JavaScript origins: `https://blockit.cashroy.uk`, `https://blockit.dpdns.org`, `http://localhost:8788` (done 2026-12-01: project `block-it-516310`, client `block it. web`).
   - Authorized redirect URIs: `https://xpjfgvqxryvtzpinhrbs.supabase.co/auth/v1/callback`
4. Copy the **Client ID** and **Client secret** straight into Supabase → Authentication → Sign In / Providers → **Google** → enable, paste both, save. The secret lives only there (never in the repo or chat).
5. Tell Claude: it sets `google_sign_in: true` in `config/site.json`, regenerates, rebuilds and (with your OK) redeploys the site.

Notes: a Google login with the same email as an existing account is **linked** to it by Supabase (automatic identity linking; both emails must be verified, and with "Confirm email" off email accounts count as verified). New Google accounts are asked "parent or accountability partner" once (or it carries over from the sign-up page). Passkeys and recovery codes work for Google accounts too. When the address changes, add the new origin to the Google client.

**Apple sign-in** is not planned for now: it needs a paid Apple Developer account (about $99 USD a year).

**Fallback (domain not ready):** Pages project `blockit-app` at `blockit-app.pages.dev`; Supabase URL Configuration with that address; "Confirm email" **off** (Supabase's built-in mailer only sends to team members). Recovery codes cover forgotten passwords. To switch email on later: steps C + D, then `email_confirmations: true`.

## Moving the site later (e.g. `cashroy.uk`)

1. In `config/site.json`: put the old `site_url` into `previous_site_urls`, set the new `site_url` (and `auth_email_sender` if the mail domain changes). Run `node tools/site-config.mjs`.
2. Cloudflare: add the new domain to the same Pages project (keep the old one attached so it can redirect). Resend: add the new sending domain. Supabase: new Site URL + redirect URLs + SMTP sender.
3. Redeploy the function (passkey origins) and the site. Desktop builds pick up the new address on their next release.
4. **Passkeys and (S14b) push permissions belong to the old address**: partners sign in with their password and add a passkey again. Passwords and recovery codes keep working.
5. After a few months, remove the old address from `previous_site_urls` and Cloudflare.
