// block it. S14b Edge Function `push-send` (Deno entry). Logic: handler.ts.
// Deploy (no Docker needed):
//   npx.cmd supabase@3.1.0 functions deploy push-send --no-verify-jwt --use-api
// verify_jwt is off: the database wakes it without a key (a call only sends
// what is already queued).
//
// Secrets (set once with `node tools/vapid-keys.mjs`, never in the repo):
//   VAPID_PRIVATE_KEY  base64url P-256 private scalar
// The public half is in config/site.json (`vapid_public_key`).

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
const priv = Deno.env.get('VAPID_PRIVATE_KEY');

Deno.serve((req) =>
  handle(req, {
    rpc: async (name, args) => {
      const { data, error } = await admin.rpc(name, args);
      if (error) throw error;
      return data;
    },
    fetch,
    vapid: priv && SITE.vapidPublicKey
      ? { publicKey: SITE.vapidPublicKey, privateKey: priv, subject: SITE.siteUrl }
      : null,
    log: (m) => console.error(m),
  })
);
