// /stats: the owner's page. Visits and download clicks counted by track.js,
// GitHub's own download counts, and every review (public and private) with
// a Hide/Show switch. Everything comes from owner-only RPCs: anyone else
// who opens the page sees "only for the site owner" and no numbers. The
// sign-in is the dashboard's (/app/), whose session this page reuses.
import { createClient } from '@supabase/supabase-js';
import { SITE } from './site.gen.js';
import { downloadOf } from './track.js';
import { starText, niceDate } from './stars.js';

const PLATFORMS = ['windows', 'mac', 'chromebook'];
const NAMES = { windows: 'Windows', mac: 'Mac', chromebook: 'Chromebook', web: 'Web app (visits)' };
const PATH_NAMES = { '/': 'Home', '/app/': 'Web app' };

// ------------------------------------------------------------ numbers

const isoDay = (d) => d.toISOString().slice(0, 10);
const daysBefore = (today, n) => isoDay(new Date(Date.parse(`${today}T00:00:00Z`) - n * 86400000));

/** owner_site_stats().visits ([[day, path, n]]) → totals and per path. */
export function visitSummary(visits, today) {
  const from7 = daysBefore(today, 6);
  const from30 = daysBefore(today, 29);
  const out = { today: 0, d7: 0, d30: 0, all: 0, byPath: {}, byDay: {} };
  for (const [day, path, n] of visits) {
    out.all += n;
    if (day === today) out.today += n;
    if (day >= from7) out.d7 += n;
    if (day >= from30) out.d30 += n;
    const p = (out.byPath[path] ??= { today: 0, d7: 0, d30: 0, all: 0 });
    p.all += n;
    if (day === today) p.today += n;
    if (day >= from7) p.d7 += n;
    if (day >= from30) p.d30 += n;
    out.byDay[day] = (out.byDay[day] ?? 0) + n;
  }
  return out;
}

/** Rows [[key, n]] → { platform: { total, versions: { v: n } } }. */
function group(rows) {
  const out = {};
  for (const { platform, version, n } of rows) {
    const g = (out[platform] ??= { total: 0, versions: {} });
    g.total += n;
    g.versions[version] = (g.versions[version] ?? 0) + n;
  }
  return out;
}

/** owner_site_stats().downloads ([[day, platform, version, n]]) → per platform. */
export function clickSummary(downloads) {
  return group(downloads.map(([, platform, version, n]) => ({ platform, version, n })));
}

/** GitHub's releases list → download_count per platform and version. Assets
 * that aren't an installer (models, test packs) are left out. */
export function githubSummary(releases) {
  const rows = [];
  for (const r of Array.isArray(releases) ? releases : []) {
    for (const a of r?.assets ?? []) {
      const d = downloadOf(a?.browser_download_url);
      if (d && Number.isFinite(a.download_count)) rows.push({ ...d, n: a.download_count });
    }
  }
  return group(rows);
}

const byVersion = (a, b) => {
  const pa = a.split('.').map(Number);
  const pb = b.split('.').map(Number);
  for (let i = 0; i < 3; i++) if (pa[i] !== pb[i]) return pb[i] - pa[i];
  return 0;
};

// ---------------------------------------------------------------- DOM

const el = (tag, props = {}, ...kids) => {
  const e = Object.assign(document.createElement(tag), props);
  e.append(...kids.filter((k) => k != null).map((k) => (typeof k === 'number' ? k.toLocaleString('en-GB') : k)));
  return e;
};
const tile = (n, label) => el('div', { className: 'st-tile' }, el('b', {}, n), el('span', {}, label));

function table(caption, head, rows, foot) {
  const tr = (cells, tagFor) => el('tr', { className: cells.sub ? 'st-sub' : '' }, ...cells.map((c, i) =>
    el(tagFor(i), { className: typeof c === 'number' ? 'n' : '' }, c)));
  return el('div', { className: 'st-wrap' }, el('table', { className: 'st-table' },
    el('caption', {}, caption),
    el('thead', {}, el('tr', {}, ...head.map((h, i) => el('th', { scope: 'col', className: i ? 'n' : '' }, h)))),
    el('tbody', {}, ...rows.map((r) => tr(r, (i) => (i ? 'td' : 'th')))),
    foot ? el('tfoot', {}, tr(foot, () => 'td')) : null));
}

function downloadsTable(caption, groups, extra) {
  const rows = [];
  let total = 0;
  for (const p of PLATFORMS) {
    const g = groups?.[p];
    if (!g) { rows.push([NAMES[p], 0]); continue; }
    total += g.total;
    rows.push([NAMES[p], g.total]);
    for (const v of Object.keys(g.versions).sort(byVersion)) rows.push(Object.assign([`v${v}`, g.versions[v]], { sub: true }));
  }
  if (extra) rows.push(extra);
  return table(caption, ['Platform / version', 'Downloads'], rows, ['Total (apps)', total]);
}

function reviewRow(r, sb, refresh) {
  const btn = el('button', { className: 'btn', type: 'button' }, r.hidden ? 'Show on the site' : 'Hide from the site');
  btn.addEventListener('click', async () => {
    btn.disabled = true;
    const { error } = await sb.rpc('owner_set_review_hidden', { p_id: r.id, p_hidden: !r.hidden });
    if (error) { btn.disabled = false; btn.textContent = "Couldn't change it"; return; }
    refresh();
  });
  return el('div', { className: 'st-review' },
    el('div', {},
      el('span', { className: 'rv-stars-shown', role: 'img', ariaLabel: `${r.stars} out of 5 stars` }, starText(r.stars)), ' ',
      el('span', { className: `st-tag ${r.is_public ? '' : 'private'}` }, r.is_public ? 'Public' : 'Private'),
      r.hidden ? el('span', { className: 'st-tag hidden' }, 'Hidden') : null,
      r.emailed ? null : el('span', { className: 'st-tag' }, 'Not emailed')),
    el('p', { className: 'rv-body' }, r.body),
    el('p', { className: 'rv-meta' }, el('b', {}, r.name || 'Anonymous'), ` · ${niceDate(r.created_at)}`),
    r.is_public ? btn : null);
}

async function githubReleases() {
  const r = await fetch('https://api.github.com/repos/cashroy/blockit/releases?per_page=100', {
    headers: { Accept: 'application/vnd.github+json' },
  });
  if (!r.ok) throw new Error(`GitHub: HTTP ${r.status}`);
  return r.json();
}

async function main() {
  const out = document.getElementById('st-out');
  const say = (...kids) => out.replaceChildren(el('p', { className: 'lead' }, ...kids));
  const sb = createClient(SITE.supabaseUrl, SITE.supabasePublishableKey, {
    auth: { persistSession: true, autoRefreshToken: true, detectSessionInUrl: false },
  });
  const { data: { session } } = await sb.auth.getSession();
  if (!session) {
    return say('Sign in first. ', el('a', { href: '/app/' }, 'Sign in on the dashboard'), ', then come back to this page.');
  }
  const { data: owner, error: ownerErr } = await sb.rpc('am_site_owner');
  if (ownerErr) return say(`Couldn't check: ${ownerErr.message}`);
  if (!owner) return say('This page is only for the site owner.');

  const [stats, reviews, gh] = await Promise.all([
    sb.rpc('owner_site_stats'),
    sb.rpc('owner_reviews'),
    githubReleases().then((v) => ({ v }), (e) => ({ e })),
  ]);
  if (stats.error) return say(`Couldn't load the numbers: ${stats.error.message}`);
  const s = stats.data;
  const v = visitSummary(s.visits ?? [], s.today);
  const web = v.byPath['/app/']?.all ?? 0;
  const ghs = gh.v ? githubSummary(gh.v) : null;
  const ghTotal = ghs ? PLATFORMS.reduce((a, p) => a + (ghs[p]?.total ?? 0), 0) : null;
  const clicks = clickSummary(s.downloads ?? []);
  const clickTotal = PLATFORMS.reduce((a, p) => a + (clicks[p]?.total ?? 0), 0);

  const paths = Object.entries(v.byPath).sort((a, b) => b[1].all - a[1].all)
    .map(([p, x]) => [PATH_NAMES[p] ?? p, x.today, x.d7, x.d30, x.all]);
  const days = Object.entries(v.byDay).sort((a, b) => (a[0] < b[0] ? 1 : -1)).slice(0, 30)
    .map(([d, n]) => [d, n]);

  const list = reviews.error ? [el('p', {}, `Couldn't load reviews: ${reviews.error.message}`)]
    : reviews.data.length ? reviews.data.map((r) => reviewRow(r, sb, main))
      : [el('p', { className: 'muted' }, 'No reviews yet.')];
  const pub = reviews.data?.filter((r) => r.is_public && !r.hidden) ?? [];
  const avg = reviews.data?.length ? (reviews.data.reduce((a, r) => a + r.stars, 0) / reviews.data.length).toFixed(1) : '–';

  out.replaceChildren(
    el('h2', {}, 'Visits.'),
    el('p', { className: 'small muted st-note' }, 'One per page per browser tab, counted only on the live site. No cookies, no IP addresses. Days are UTC.'),
    el('div', { className: 'st-tiles' }, tile(v.today, 'Today'), tile(v.d7, 'Last 7 days'), tile(v.d30, 'Last 30 days'), tile(v.all, 'All time')),
    table('By page', ['Page', 'Today', '7 days', '30 days', 'All time'], paths),
    table('By day (last 30 with visits)', ['Day', 'Visits'], days),

    el('h2', {}, 'Downloads.'),
    el('div', { className: 'st-tiles' },
      tile(ghTotal ?? '–', 'GitHub, all time'), tile(clickTotal, 'Clicks on the site'), tile(web, 'Web app visits')),
    gh.e ? el('p', { className: 'small muted st-note' }, `GitHub counts unavailable (${gh.e.message}).`)
      : downloadsTable('From GitHub (every download of the file, any source)', ghs, [NAMES.web, web]),
    downloadsTable('Download clicks on this site (since counting started)', clicks),

    el('h2', {}, 'Reviews.'),
    el('div', { className: 'st-tiles' }, tile(reviews.data?.length ?? 0, 'All reviews'), tile(pub.length, 'Shown on the site'), tile(avg, 'Average stars')),
    ...list,
  );
}

if (typeof document !== 'undefined') main().catch((e) => {
  document.getElementById('st-out').textContent = `Something went wrong: ${e.message}`;
});
