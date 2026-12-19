// Shared by /reviews and /stats.
export const starText = (n) => '★'.repeat(n) + '☆'.repeat(5 - n);

export function summary(list) {
  if (!list.length) return null;
  const avg = list.reduce((a, r) => a + r.stars, 0) / list.length;
  return { avg: Math.round(avg * 10) / 10, count: list.length };
}

export function niceDate(iso, now = new Date()) {
  const d = new Date(iso);
  const opts = { day: 'numeric', month: 'long' };
  if (d.getFullYear() !== now.getFullYear()) opts.year = 'numeric';
  return d.toLocaleDateString('en-GB', opts);
}
