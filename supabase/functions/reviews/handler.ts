// block it. Edge Function `reviews`: stores a review from the site's
// /reviews form and emails it to the owner.
//
// POST { stars: 1-5, body, name?, public: boolean, token?, website?, ms? }
//   token    Cloudflare Turnstile response (needed once TURNSTILE_SECRET is set)
//   website  honeypot: a field people never see; bots fill it in
//   ms       how long the form was open, in ms (people take more than 3 s)
//
// Nothing about the sender is stored or sent on: no IP (Turnstile is asked
// without one), no email address, no user agent. The email to the owner is
// plain text with the stars, the text, the name and public/private.

export type Deps = {
  origins: readonly string[];
  rpc: (name: string, args: Record<string, unknown>) => Promise<any>;
  fetch: typeof fetch;
  turnstileSecret?: string | null; // unset: no Turnstile check
  resendKey?: string | null; // unset: reviews are stored, not emailed
  ownerEmail?: string | null;
  sender: string; // e.g. blockit@cashroy.uk
  siteUrl: string;
  log?: (msg: string) => void;
};

const MIN_MS = 3000;

function cors(origin: string | null, origins: readonly string[]): Record<string, string> {
  const h: Record<string, string> = { Vary: 'Origin' };
  if (origin && origins.includes(origin)) {
    h['Access-Control-Allow-Origin'] = origin;
    h['Access-Control-Allow-Methods'] = 'POST, OPTIONS';
    h['Access-Control-Allow-Headers'] = 'content-type, apikey, authorization, x-client-info';
    h['Access-Control-Max-Age'] = '86400';
  }
  return h;
}

export function stars(n: number): string {
  return '★'.repeat(n) + '☆'.repeat(5 - n);
}

export function emailFor(r: { stars: number; body: string; name: string | null; isPublic: boolean }, siteUrl: string) {
  const who = r.name ? r.name : 'No name given';
  const where = r.isPublic ? 'Public (shown on the reviews page)' : 'Private (only you see it)';
  return {
    subject: `New review: ${stars(r.stars)} (${r.isPublic ? 'public' : 'private'})`,
    text: [
      `${stars(r.stars)}  ${r.stars} out of 5`,
      '',
      r.body,
      '',
      `From: ${who}`,
      where,
      '',
      `Every review, and a Hide button for public ones: ${siteUrl}/stats`,
    ].join('\n'),
  };
}

export async function handle(req: Request, d: Deps): Promise<Response> {
  const origin = req.headers.get('origin');
  const h = cors(origin, d.origins);
  const json = (status: number, body: unknown) =>
    new Response(JSON.stringify(body), { status, headers: { ...h, 'content-type': 'application/json' } });

  if (req.method === 'OPTIONS') return new Response(null, { status: 204, headers: h });
  if (req.method !== 'POST') return json(405, { error: 'POST only' });
  if (!origin || !d.origins.includes(origin)) return json(403, { error: 'wrong site' });

  let b: any;
  try {
    b = await req.json();
  } catch {
    return json(400, { error: 'bad request' });
  }
  if (!b || typeof b !== 'object') return json(400, { error: 'bad request' });

  // Bots: a filled honeypot or an instant send get a normal-looking "thanks"
  // and nothing is stored.
  if (typeof b.website === 'string' && b.website.trim() !== '') return json(200, { ok: true });
  if (typeof b.ms === 'number' && b.ms < MIN_MS) return json(200, { ok: true });

  const n = Number(b.stars);
  const body = typeof b.body === 'string' ? b.body.trim() : '';
  const name = typeof b.name === 'string' ? b.name.trim() : '';
  const isPublic = b.public === true;
  if (!Number.isInteger(n) || n < 1 || n > 5) return json(400, { error: 'Pick 1 to 5 stars.' });
  if (!body) return json(400, { error: 'Write a few words.' });
  if (body.length > 1000) return json(400, { error: 'Keep it under 1000 characters.' });
  if (name.length > 40) return json(400, { error: 'Keep the name under 40 characters.' });

  if (d.turnstileSecret) {
    const token = typeof b.token === 'string' ? b.token : '';
    if (!token) return json(400, { error: 'Please finish the check above the button.' });
    let ok = false;
    try {
      const r = await d.fetch('https://challenges.cloudflare.com/turnstile/v0/siteverify', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ secret: d.turnstileSecret, response: token }),
      });
      ok = r.ok && (await r.json())?.success === true;
    } catch (e) {
      d.log?.(`turnstile: ${(e as Error).message}`);
    }
    if (!ok) return json(400, { error: "The check didn't pass. Please try it again." });
  }

  let id: string;
  try {
    id = await d.rpc('submit_review', { p_stars: n, p_body: body, p_name: name || null, p_public: isPublic });
  } catch (e) {
    const m = String((e as Error)?.message ?? e);
    if (m.startsWith('busy')) return json(429, { error: 'Lots of reviews right now. Please try again in an hour.' });
    d.log?.(`submit_review: ${m}`);
    return json(500, { error: "Couldn't save it. Please try again." });
  }

  // Email the owner. A failure keeps the review (it shows on /stats, not
  // marked as emailed).
  if (d.resendKey && d.ownerEmail) {
    try {
      const m = emailFor({ stars: n, body, name: name || null, isPublic }, d.siteUrl);
      const r = await d.fetch('https://api.resend.com/emails', {
        method: 'POST',
        headers: { authorization: `Bearer ${d.resendKey}`, 'content-type': 'application/json' },
        body: JSON.stringify({ from: `block it. <${d.sender}>`, to: [d.ownerEmail], subject: m.subject, text: m.text }),
      });
      if (r.ok) await d.rpc('mark_review_emailed', { p_id: id });
      else d.log?.(`resend: HTTP ${r.status}`);
    } catch (e) {
      d.log?.(`resend: ${(e as Error).message}`);
    }
  }
  return json(200, { ok: true });
}
