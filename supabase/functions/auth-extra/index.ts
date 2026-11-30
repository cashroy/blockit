// block it. S14 Edge Function `auth-extra` (Deno entry). Logic: handler.ts.
// Deploy (no Docker needed):
//   npx.cmd supabase@3.1.0 functions deploy auth-extra --no-verify-jwt --use-api
// verify_jwt is off because sign-in happens before there is a session; the
// signed-in actions check the user's JWT themselves.
//
// The service key comes from the function's own environment (Supabase sets
// it); it is never in the repo.

import {
  generateAuthenticationOptions,
  generateRegistrationOptions,
  verifyAuthenticationResponse,
  verifyRegistrationResponse,
} from 'npm:@simplewebauthn/server@14.1.0';
import { createClient } from 'npm:@supabase/supabase-js@2.119.0';
import { handle } from './handler.ts';
import { SITE } from '../_shared/site.gen.ts';

const url = Deno.env.get('SUPABASE_URL')!;

function secretKey(): string {
  // New API keys: SUPABASE_SECRET_KEYS = {"default": "sb_secret_..."}; else the legacy JWT key.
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

const noSession = { auth: { persistSession: false, autoRefreshToken: false, detectSessionInUrl: false } };
const admin = createClient(url, secretKey(), noSession);

async function issueSession(userId: string) {
  const { data: u, error: e1 } = await admin.auth.admin.getUserById(userId);
  if (e1 || !u?.user?.email) throw new Error('user lookup failed');
  // A magic-link token made here and used at once: no email is sent.
  const { data: link, error: e2 } = await admin.auth.admin.generateLink({ type: 'magiclink', email: u.user.email });
  if (e2 || !link?.properties?.hashed_token) throw new Error('link failed');
  const pub = createClient(url, SITE.supabasePublishableKey, noSession);
  const { data, error } = await pub.auth.verifyOtp({ type: 'magiclink', token_hash: link.properties.hashed_token });
  if (error || !data.session) throw new Error('session failed');
  const s = data.session;
  return {
    access_token: s.access_token,
    refresh_token: s.refresh_token,
    expires_in: s.expires_in,
    expires_at: s.expires_at,
    token_type: s.token_type,
  };
}

Deno.serve((req) =>
  handle(req, {
    origins: SITE.origins,
    rpName: SITE.name,
    webauthn: {
      generateRegistrationOptions,
      verifyRegistrationResponse,
      generateAuthenticationOptions,
      verifyAuthenticationResponse,
    },
    rpc: async (name, args) => {
      const { data, error } = await admin.rpc(name, args);
      if (error) throw error;
      return data;
    },
    userFromJwt: async (jwt) => {
      const { data, error } = await admin.auth.getUser(jwt);
      if (error || !data?.user) return null;
      return { id: data.user.id, email: data.user.email ?? null, is_anonymous: !!data.user.is_anonymous };
    },
    issueSession,
    setPassword: async (userId, password) => {
      const { error } = await admin.auth.admin.updateUserById(userId, { password });
      if (error) throw new Error(error.message);
    },
    deleteUser: async (userId) => {
      const { error } = await admin.auth.admin.deleteUser(userId);
      if (error) throw new Error(error.message);
    },
    log: (m) => console.error(m),
  })
);
