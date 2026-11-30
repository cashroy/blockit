// QR codes made and read on the phone itself (no QR web service).
//   pairLink(code)   the deep link a PC's QR (or an invite) carries
//   codeFromText(t)  a pairing code from a scanned link or typed text
//   qrSvg(text)      an <svg> element (qrcode-generator, MIT)

import qrcode from 'qrcode-generator';
import { SITE } from './site.gen.js';

const CODE = /^[A-HJKMNP-Z2-9]{8}$/;

export function pairLink(code, base = SITE.siteUrl) {
  const c = String(code).toUpperCase().replace(/[^A-Z0-9]/g, '');
  return `${base}/app/#/pair/${c.slice(0, 4)}-${c.slice(4, 8)}`;
}

// Accepts our deep link (any of our addresses) or just the code.
export function codeFromText(text, origins = [SITE.siteUrl, ...SITE.previousOrigins, ...SITE.devOrigins]) {
  const t = String(text ?? '').trim();
  const m = t.match(/^(https?:\/\/[^/#?]+)\/app\/#\/pair\/([A-Za-z0-9-]{8,9})$/);
  if (m) {
    if (!origins.includes(m[1])) return null; // someone else's link
    const c = m[2].toUpperCase().replace(/-/g, '');
    return CODE.test(c) ? `${c.slice(0, 4)}-${c.slice(4)}` : null;
  }
  const c = t.toUpperCase().replace(/[\s-]/g, '');
  return CODE.test(c) ? `${c.slice(0, 4)}-${c.slice(4)}` : null;
}

export function qrMatrix(text) {
  const qr = qrcode(0, 'M');
  qr.addData(text, 'Byte');
  qr.make();
  const n = qr.getModuleCount();
  return Array.from({ length: n }, (_, r) => Array.from({ length: n }, (_, c) => qr.isDark(r, c)));
}

export function qrSvg(text, label = 'QR code') {
  const m = qrMatrix(text);
  const n = m.length + 8; // 4-module quiet zone
  let d = '';
  m.forEach((row, r) => row.forEach((on, c) => { if (on) d += `M${c + 4} ${r + 4}h1v1h-1z`; }));
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('viewBox', `0 0 ${n} ${n}`);
  svg.setAttribute('class', 'qr');
  svg.setAttribute('role', 'img');
  svg.setAttribute('aria-label', label);
  svg.setAttribute('shape-rendering', 'crispEdges');
  const bg = document.createElementNS(ns, 'rect');
  bg.setAttribute('width', n);
  bg.setAttribute('height', n);
  bg.setAttribute('fill', '#fff');
  const p = document.createElementNS(ns, 'path');
  p.setAttribute('d', d);
  p.setAttribute('fill', '#0b0b0b');
  svg.append(bg, p);
  return svg;
}
