// block it. S14b: make the Web Push (VAPID) key pair, once.
//
//   node tools/vapid-keys.mjs [--yes]   (--yes: the owner OK'd it; agent runs need it)
//
// * The private key goes straight into the hosted project's Edge Function
//   secrets (VAPID_PRIVATE_KEY) through the Supabase CLI, via a temporary
//   env file that is deleted at once. It is never printed or saved here.
// * Only then is the public key written to config/site.json
//   (`vapid_public_key`) and the generated copies refreshed.
//
// Needs the Supabase CLI logged in (desktop PC). Making a new pair later
// means every partner turns notifications on again (old subscriptions are
// tied to the old public key).

import { generateKeyPairSync } from 'node:crypto';
import { readFileSync, writeFileSync, rmSync, mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { spawnSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), '..');
const sitePath = path.join(root, 'config', 'site.json');
const site = JSON.parse(readFileSync(sitePath, 'utf8'));
const project = JSON.parse(readFileSync(path.join(root, 'supabase', 'project.json'), 'utf8'));

if (site.vapid_public_key && !process.argv.includes('--replace')) {
  console.error('config/site.json already has a vapid_public_key. Pass --replace to make a new pair (partners must turn notifications on again).');
  process.exit(1);
}

const { publicKey, privateKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' });
const pub = publicKey.export({ format: 'jwk' });
const priv = privateKey.export({ format: 'jwk' });
const raw = Buffer.concat([Buffer.from([4]), Buffer.from(pub.x, 'base64url'), Buffer.from(pub.y, 'base64url')]);
const publicB64 = raw.toString('base64url');

const ref = project.ref ?? new URL(project.url).hostname.split('.')[0];
const dir = mkdtempSync(path.join(tmpdir(), 'blockit-vapid-'));
const envFile = path.join(dir, 'vapid.env');
let ok = false;
try {
  writeFileSync(envFile, `VAPID_PRIVATE_KEY=${priv.d}\n`, { mode: 0o600 });
  const npx = process.platform === 'win32' ? 'npx.cmd' : 'npx';
  const r = spawnSync(npx, ['supabase@3.1.0', 'secrets', 'set', '--env-file', envFile, `--remote=${ref}`, ...(process.argv.includes('--yes') ? ['--yes'] : [])],
    { stdio: 'inherit', shell: process.platform === 'win32' });
  ok = r.status === 0;
} finally {
  rmSync(dir, { recursive: true, force: true });
}
if (!ok) {
  console.error('Setting the secret failed; nothing was changed.');
  process.exit(1);
}

site.vapid_public_key = publicB64;
writeFileSync(sitePath, JSON.stringify(site, null, 2) + '\n');
console.log(`VAPID_PRIVATE_KEY set on ${ref}. Public key written to config/site.json.`);
spawnSync(process.execPath, [path.join(root, 'tools', 'site-config.mjs')], { stdio: 'inherit' });
