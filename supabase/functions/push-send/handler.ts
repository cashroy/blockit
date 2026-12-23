// block it. S14b Edge Function `push-send`: drains the push outbox.
//
// Called by the database (pg_net, right after an alert event or an unblock
// request is stored; pg_cron catches up every minute). It takes no input
// and holds no data of its own: a call only sends what is already queued,
// so it needs no secret from the caller. Messages say which PC and what
// kind of thing happened, never what was on screen.

import { importVapidKey, sendPush, type Vapid } from '../_shared/webpush.ts';

export type Row = {
  outbox_id: number;
  device_id: string;
  device_name: string;
  mode: string;
  kind: 'request' | 'alert' | 'struggling' | 'summary' | 'wrong' | 'update';
  event_kind: string | null;
  detail: string | null;
  sub_id: string;
  endpoint: string;
  p256dh: string;
  auth: string;
};

export type Deps = {
  rpc: (name: string, args: Record<string, unknown>) => Promise<any>;
  fetch: typeof fetch;
  vapid: Vapid | null;
  log?: (msg: string) => void;
};

const words = (d: string | null) => String(d ?? '').split(',').filter(Boolean);

// Same meaning as the dashboard's red lines (apps/partner-web/src/events.js).
export function alertText(kind: string | null, detail: string | null): string {
  const d = words(detail);
  switch (kind) {
    case 'tamper':
      if (d.includes('silent')) return 'went silent without shutting down or sleeping';
      if (d.includes('service_gap')) return 'protection was off for a while';
      return 'possible tampering';
    case 'service_stop':
      return 'someone stopped protection';
    case 'uninstall_started':
      return 'block it. was uninstalled';
    case 'uninstall_refused':
      return 'someone tried to uninstall block it.';
    case 'protection_off':
      return 'a protection was turned off';
    case 'remote_off':
      return 'online features were turned off';
    case 'partner_removed':
      return 'a partner was removed';
    case 'partner_left':
      return 'a partner left';
    default:
      return 'needs a look';
  }
}

// S15 weekly summary: "blocks=3,streak=12,struggling=1" -> one sentence.
export function summaryText(detail: string | null): string {
  const v: Record<string, number> = {};
  for (const kv of words(detail)) {
    const [k, n] = kv.split('=');
    if (k && /^\d{1,7}$/.test(n ?? '')) v[k] = Number(n);
  }
  const n = (x: number | undefined, one: string, many: string) => `${x ?? 0} ${(x ?? 0) === 1 ? one : many}`;
  const parts = [`${n(v.blocks, 'block', 'blocks')} this week`, `a ${n(v.streak, 'day', 'day')} streak`];
  if (v.struggling) parts.push(`“I’m struggling” ${n(v.struggling, 'time', 'times')}`);
  if (v.wrong) parts.push(`marked a block wrong ${n(v.wrong, 'time', 'times')}`);
  return `Weekly summary: ${parts.join(', ')}.`;
}

// 1 -> "1st", 2 -> "2nd", 11 -> "11th".
export function ordinal(n: number): string {
  const t = n % 100;
  if (t >= 11 && t <= 13) return `${n}th`;
  return `${n}${['th', 'st', 'nd', 'rd'][n % 10] ?? 'th'}`;
}

// S17c "This is wrong": "<nth>,<one|burst>,<app>" (app last, may hold commas).
export function wrongText(detail: string | null): { body: string; burst: boolean } {
  const d = String(detail ?? '');
  const [a, b] = d.split(',', 2);
  const rest = d.split(',').slice(2).join(',');
  const nth = /^\d{1,2}$/.test(a ?? '') ? Number(a) : 0;
  const app = rest.replace(/[^\p{L}\p{N} ._()+-]/gu, '').slice(0, 64).trim();
  const where = app ? ` in ${app}` : '';
  const when = nth >= 1 ? `, ${ordinal(nth)} today` : '';
  const burst = b === 'burst';
  const body = burst
    ? `Marked blocks wrong again${where}${when}. More than once in 10 minutes: a check-in could help.`
    : `Marked a block wrong${where}${when}.`;
  return { body, burst };
}

// Capital first letter and one full stop; "block it." always stays lowercase.
export function sentence(t: string): string {
  const s = t.startsWith('block it.') ? t : t.charAt(0).toUpperCase() + t.slice(1);
  return s.endsWith('.') ? s : `${s}.`;
}

export function message(r: Row) {
  const url = `/app/#/d/${r.device_id}`;
  if (r.kind === 'request') {
    return { title: r.device_name, body: 'Asking to unblock something.', url, tag: `req-${r.device_id}` };
  }
  if (r.kind === 'update') {
    return { title: r.device_name, body: 'Asking to update block it.', url, tag: `update-${r.device_id}` };
  }
  if (r.kind === 'struggling') {
    // S15: they pressed "I'm struggling" (nothing else is known or sent).
    return { title: r.device_name, body: 'They pressed “I’m struggling”. A kind message could help.', url, tag: `struggling-${r.device_id}` };
  }
  if (r.kind === 'wrong') {
    const w = wrongText(r.detail);
    // A burst gets its own tag so it shows as a new alert, not a quiet update.
    return { title: r.device_name, body: w.body, url, tag: `${w.burst ? 'wrong-burst' : 'wrong'}-${r.device_id}` };
  }
  if (r.kind === 'summary') {
    return { title: r.device_name, body: summaryText(r.detail), url, tag: `summary-${r.device_id}` };
  }
  // The phone already shows "block it." as the sender: title = PC name.
  return { title: r.device_name, body: sentence(alertText(r.event_kind, r.detail)), url, tag: `alert-${r.device_id}` };
}

export async function handle(req: Request, deps: Deps): Promise<Response> {
  if (req.method !== 'POST' && req.method !== 'GET') return new Response(null, { status: 405 });
  if (!deps.vapid) {
    deps.log?.('push-send: VAPID keys are not set');
    return Response.json({ error: 'not configured' }, { status: 503 });
  }
  const key = await importVapidKey(deps.vapid);
  let sent = 0;
  let gone = 0;
  let failed = 0;
  // Up to 4 batches of 50 per call; the cron picks up anything left.
  for (let round = 0; round < 4; round++) {
    const rows: Row[] = (await deps.rpc('svc_push_take', {})) ?? [];
    for (const r of rows) {
      try {
        const res = await sendPush(deps.fetch, r, message(r), deps.vapid, key);
        if (res.gone) {
          gone++;
          await deps.rpc('svc_push_gone', { p_sub: r.sub_id });
        } else if (res.status >= 200 && res.status < 300) {
          sent++;
        } else {
          failed++;
          deps.log?.(`push-send: ${new URL(r.endpoint).host} said ${res.status}`);
        }
      } catch (e: any) {
        failed++;
        deps.log?.(`push-send: ${e?.message ?? e}`);
      }
    }
    const outboxRows = new Set(rows.map((r) => r.outbox_id));
    if (outboxRows.size < 50) break;
  }
  return Response.json({ sent, gone, failed });
}
