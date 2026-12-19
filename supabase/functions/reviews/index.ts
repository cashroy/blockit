// block it. Edge Function `reviews` (Deno entry). Logic: handler.ts.
// Deploy (no Docker needed):
//   npx.cmd supabase@3.1.0 functions deploy reviews --no-verify-jwt --use-api --yes
// verify_jwt is off: reviewers have no account.
//
// Secrets (Supabase dashboard > Edge Functions > Secrets, never in the repo):
//   OWNER_EMAIL       where every review is sent
//   RESEND_API_KEY    a Resend key with sending access for cashroy.uk
//   TURNSTILE_SECRET  Cloudflare Turnstile secret key (optional; its site key
//                     goes in config/site.json `turnstile_site_key`)

import { createClient } from 'npm:@supabase/supabase-js@2.119.0';
import { handle } from './handler.ts';
import { SITE } from '../_shared/site.gen.ts';

const url = Deno.env.get('SUPABASE_URL')!;

function secretKey(): string {
  const many = Deno.env.get('SUPABASE_SECRET_KEYS');
  if (many) {
    try {
      const k = JSON.parse(many);
      const v = k.default ?? Object.values(k)[0];
      if (typeof v === 'string' && v) return v;
    } catch { /* fall through */ }
  }
  const legacy = Deno.env.get('SUPABASE_SERVICE_ROLE_KEY');
  if (!legacy) throw new Error('no service key in the function environment');
  return legacy;
}

const admin = createClient(url, secretKey(), {
  auth: { persistSession: false, autoRefreshToken: false, detectSessionInUrl: false },
});

Deno.serve((req) =>
  handle(req, {
    origins: SITE.origins,
    rpc: async (name, args) => {
      const { data, error } = await admin.rpc(name, args);
      if (error) throw error;
      return data;
    },
    fetch,
    turnstileSecret: Deno.env.get('TURNSTILE_SECRET') ?? null,
    resendKey: Deno.env.get('RESEND_API_KEY') ?? null,
    ownerEmail: Deno.env.get('OWNER_EMAIL') ?? null,
    sender: SITE.authEmailSender,
    siteUrl: SITE.siteUrl,
    log: (m) => console.error(m),
  })
);
