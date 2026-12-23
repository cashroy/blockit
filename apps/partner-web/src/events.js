// Turns device_events rows (kind + detail words + counts, never screen
// content) into short lines for the dashboard. tone: alert | block | info.

const CATEGORY = {
  explicit_image: 'explicit image',
  explicit_text: 'explicit text',
  adult_domain: 'adult site',
  suggestive: 'suggestive content',
};

function words(detail) {
  return String(detail ?? '').split(',').filter(Boolean);
}

// 1 -> "1st", 2 -> "2nd", 11 -> "11th".
export function ordinal(n) {
  const t = n % 100;
  if (t >= 11 && t <= 13) return `${n}th`;
  return `${n}${['th', 'st', 'nd', 'rd'][n % 10] ?? 'th'}`;
}

export function describe(e) {
  const d = words(e.detail);
  const n = Number(e.count ?? 1);
  const app = e.app_name ? ` in ${e.app_name}` : '';
  switch (e.kind) {
    case 'block': {
      const what = CATEGORY[e.category] ?? 'content';
      const where = e.domain ? ` on ${e.domain}` : app;
      return { tone: 'block', text: `${n === 1 ? 'Blocked' : `Blocked ${n}×`}: ${what}${where}` };
    }
    case 'unblock_request':
      return { tone: 'info', text: `Asked to unblock something${app}` };
    case 'service_start':
      if (d.includes('unclean')) return { tone: 'alert', text: 'Protection restarted after a crash or power cut' };
      if (d.includes('wake')) return { tone: 'info', text: 'PC woke up' };
      return { tone: 'info', text: 'PC started, protection on' };
    case 'service_stop':
      if (d.includes('shutdown')) return { tone: 'info', text: 'PC shut down' };
      if (d.includes('sleep')) return { tone: 'info', text: 'PC went to sleep' };
      return { tone: 'alert', text: 'Someone stopped protection' };
    case 'uninstall_started':
      return { tone: 'alert', text: 'block it. was uninstalled (with the password or a token)' };
    case 'uninstall_refused':
      return { tone: 'alert', text: 'Someone tried to uninstall block it.' };
    case 'paused':
      return { tone: 'info', text: 'Protection paused' };
    case 'resumed':
      return { tone: 'info', text: 'Protection resumed' };
    case 'protection_off': {
      const parts = d.map((w) => ({ hosts: 'SafeSearch', browser_policies: 'browser locks', dns: 'family DNS' })[w] ?? w);
      return { tone: 'alert', text: `Turned off: ${parts.join(', ') || 'a protection'}` };
    }
    case 'password_reset':
      return { tone: 'info', text: 'Password was reset from here' };
    case 'password_changed':
      return { tone: 'info', text: 'block it. password was changed on the PC' };
    case 'struggling':
      return { tone: 'info', text: 'Pressed "I\'m struggling"' };
    case 'marked_wrong': {
      // S17c: "This is wrong" used after its wait; count = which use that day.
      const nth = n >= 1 && n <= 99 ? `, ${ordinal(n)} today` : '';
      if (d.includes('ask')) return { tone: 'info', text: `Said a block was wrong${app} and asked you${nth}` };
      return { tone: n >= 2 ? 'alert' : 'info', text: `Marked a block wrong${app}${nth}` };
    }
    case 'tamper':
      if (d.includes('silent')) return { tone: 'alert', text: 'Went silent without shutting down or sleeping' };
      if (d.includes('service_gap')) return { tone: 'alert', text: 'Protection was off for a while' };
      return { tone: 'alert', text: 'Possible tampering' };
    case 'settings_changed':
      return { tone: 'info', text: `Settings changed${d.length ? `: ${d.join(', ')}` : ''}` };
    case 'update_requested':
      return { tone: 'info', text: `Asked to update block it.${d[0] ? ` to ${d[0]}` : ''}` };
    case 'remote_off':
      return { tone: 'alert', text: 'Online features were turned off on the PC' };
    case 'partner_removed':
      return { tone: 'alert', text: 'A partner was removed from this PC' };
    default:
      return { tone: 'info', text: e.kind };
  }
}

// Online if it checked in within the last 12 minutes (check-in is every 5).
export function deviceStatus(device, now = Date.now()) {
  if (!device.last_seen_at) return { online: false, text: 'Never online yet' };
  const ago = now - new Date(device.last_seen_at).getTime();
  if (ago < 12 * 60 * 1000) return { online: true, text: 'Online' };
  return { online: false, text: `Last seen ${timeAgo(ago)}` };
}

export function timeAgo(ms) {
  const m = Math.round(ms / 60000);
  if (m < 1) return 'just now';
  if (m < 60) return `${m} min ago`;
  const h = Math.round(m / 60);
  if (h < 24) return `${h} h ago`;
  const days = Math.round(h / 24);
  return `${days} day${days === 1 ? '' : 's'} ago`;
}

// S25: the requests still worth answering, newest first: pending (not
// answered, not withdrawn by the PC) and under a day old (a block screen
// doesn't wait that long; an offline PC withdraws them when it's back).
export const REQUEST_MAX_AGE_MS = 24 * 3600e3;
export function openRequests(reqs, now = Date.now()) {
  return reqs.filter((r) => r.status === 'pending' && now - new Date(r.created_at) < REQUEST_MAX_AGE_MS)
    .sort((a, b) => String(b.created_at).localeCompare(String(a.created_at)));
}

// The update this device last asked for (within a day), while it's still newer
// than what it runs; null otherwise.
export function updateRequest(device, events, isNewer, now = Date.now()) {
  const e = events.find((x) => x.kind === 'update_requested');
  const version = words(e?.detail)[0];
  if (!version || !device?.app_version || now - new Date(e.occurred_at) > REQUEST_MAX_AGE_MS) return null;
  return isNewer(version, device.app_version) ? version : null;
}

// Is the device paused right now? From its latest paused/resumed events and
// the pause commands it applied.
export function pauseState(events) {
  const last = events.find((e) => e.kind === 'paused' || e.kind === 'resumed');
  return last?.kind === 'paused';
}
