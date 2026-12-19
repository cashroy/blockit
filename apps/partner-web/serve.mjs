// Local preview of dist/ at http://localhost:8788 (a dev origin in
// config/site.json, so passkeys work here too: RP ID "localhost").
import { createServer } from 'node:http';
import { readFile, stat } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const dist = path.join(path.dirname(fileURLToPath(import.meta.url)), 'dist');
const port = Number(process.env.PORT ?? 8788);
const types = { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript', '.css': 'text/css', '.png': 'image/png',
  '.svg': 'image/svg+xml', '.webmanifest': 'application/manifest+json', '.json': 'application/json', '.ttf': 'font/ttf' };

const server = async (req, res) => {
  const url = new URL(req.url, 'http://x');
  let p = path.normalize(path.join(dist, decodeURIComponent(url.pathname)));
  if (!p.startsWith(dist)) return res.writeHead(403).end();
  try {
    // Like Cloudflare Pages: /reviews serves reviews.html.
    if (!path.extname(p)) await stat(`${p}.html`).then(() => { p = `${p}.html`; }, () => {});
    if ((await stat(p)).isDirectory()) p = path.join(p, 'index.html');
    const body = await readFile(p);
    res.writeHead(200, { 'content-type': types[path.extname(p)] ?? 'application/octet-stream', 'cache-control': 'no-cache' });
    res.end(body);
  } catch {
    res.writeHead(404, { 'content-type': 'text/plain' }).end('not found');
  }
};
// Both loopbacks, so "localhost" works whichever one it resolves to; never the LAN.
for (const host of ['127.0.0.1', '::1']) createServer(server).listen(port, host).on('error', () => {});
console.log(`http://localhost:${port}/`);
