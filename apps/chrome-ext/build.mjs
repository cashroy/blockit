// Build the unpacked extension into dist/ (and with --zip, a zip of it).
//
//   node build.mjs            cargo build (wasm) + copy everything into dist/
//   node build.mjs --no-cargo use the .wasm already built
//   node build.mjs --zip      also write blockit-chromebook-<version>.zip
//
// Needs: the Rust wasm32-unknown-unknown target, `npm ci` (onnxruntime-web,
// pinned) and the int8 models in ../../models (git-ignored, see MODELS.md).

import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, '../..');
const dist = path.join(here, 'dist');
const args = new Set(process.argv.slice(2));

const MODELS = ['nsfw_mobilenet_v2_140_224.int8.onnx', 'nudenet_320n.int8.onnx', 'nsfw_checker.int8.onnx'];
const ORT = ['ort.wasm.min.mjs', 'ort-wasm-simd-threaded.mjs', 'ort-wasm-simd-threaded.wasm'];

const wasmDir = path.join(here, 'wasm');
const wasmOut = path.join(wasmDir, 'target/wasm32-unknown-unknown/release/blockit_ext_wasm.wasm');

if (!args.has('--no-cargo')) {
  execFileSync('cargo', ['build', '--release', '--target', 'wasm32-unknown-unknown'], { cwd: wasmDir, stdio: 'inherit' });
}

fs.rmSync(dist, { recursive: true, force: true });
fs.mkdirSync(dist, { recursive: true });

function copy(from, to) {
  fs.mkdirSync(path.dirname(to), { recursive: true });
  fs.copyFileSync(from, to);
}
function need(p, hint) {
  if (!fs.existsSync(p)) {
    console.error(`missing ${path.relative(root, p)}: ${hint}`);
    process.exit(1);
  }
  return p;
}

for (const f of fs.readdirSync(path.join(here, 'src'))) copy(path.join(here, 'src', f), path.join(dist, f));
copy(need(wasmOut, 'run without --no-cargo'), path.join(dist, 'blockit.wasm'));

const ortDir = path.join(here, 'node_modules/onnxruntime-web/dist');
for (const f of ORT) copy(need(path.join(ortDir, f), 'run npm ci'), path.join(dist, 'ort', f));

for (const m of MODELS) copy(need(path.join(root, 'models', m), 'see models/MODELS.md'), path.join(dist, 'models', m));
copy(path.join(root, 'models/MODELS.md'), path.join(dist, 'models', 'MODELS.md'));

copy(path.join(root, 'design/theme.css'), path.join(dist, 'theme.css'));
const fonts = path.join(root, 'design/fonts');
for (const f of fs.existsSync(fonts) ? fs.readdirSync(fonts) : []) {
  if (f.endsWith('.ttf')) copy(path.join(fonts, f), path.join(dist, 'fonts', f));
}
copy(path.join(root, 'LICENSE'), path.join(dist, 'LICENSE'));

// ------------------------------------------------- placeholder icon (red dot)

function png(size) {
  const raw = Buffer.alloc((size * 4 + 1) * size);
  const c = (size - 1) / 2;
  const r = size * 0.36;
  for (let y = 0; y < size; y++) {
    raw[y * (size * 4 + 1)] = 0;
    for (let x = 0; x < size; x++) {
      // Anti-aliased disc in --red (#e10600) on transparent.
      let cover = 0;
      for (let sy = 0; sy < 4; sy++)
        for (let sx = 0; sx < 4; sx++) {
          const dx = x + (sx + 0.5) / 4 - 0.5 - c;
          const dy = y + (sy + 0.5) / 4 - 0.5 - c;
          if (dx * dx + dy * dy <= r * r) cover++;
        }
      const o = y * (size * 4 + 1) + 1 + x * 4;
      raw[o] = 0xe1;
      raw[o + 1] = 0x06;
      raw[o + 2] = 0x00;
      raw[o + 3] = Math.round((cover / 16) * 255);
    }
  }
  const chunk = (type, data) => {
    const len = Buffer.alloc(4);
    len.writeUInt32BE(data.length);
    const td = Buffer.concat([Buffer.from(type), data]);
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(zlib.crc32(td));
    return Buffer.concat([len, td, crc]);
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(size, 0);
  ihdr.writeUInt32BE(size, 4);
  ihdr.set([8, 6, 0, 0, 0], 8);
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr),
    chunk('IDAT', zlib.deflateSync(raw)),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}
fs.mkdirSync(path.join(dist, 'icons'), { recursive: true });
for (const s of [16, 32, 48, 128]) fs.writeFileSync(path.join(dist, 'icons', `${s}.png`), png(s));

// ---------------------------------------------------------------------- zip

function files(dir, base = dir) {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const p = path.join(dir, e.name);
    return e.isDirectory() ? files(p, base) : [path.relative(base, p).split(path.sep).join('/')];
  });
}

function zip(dir, out) {
  const parts = [];
  const central = [];
  let off = 0;
  for (const name of files(dir).sort()) {
    const data = fs.readFileSync(path.join(dir, name));
    const comp = zlib.deflateRawSync(data, { level: 9 });
    const crc = zlib.crc32(data);
    const n = Buffer.from(name);
    const h = Buffer.alloc(30);
    h.writeUInt32LE(0x04034b50, 0);
    h.writeUInt16LE(20, 4);
    h.writeUInt16LE(0x0800, 6); // UTF-8 names
    h.writeUInt16LE(8, 8);
    h.writeUInt32LE(0, 10); // no time: reproducible
    h.writeUInt32LE(crc, 14);
    h.writeUInt32LE(comp.length, 18);
    h.writeUInt32LE(data.length, 22);
    h.writeUInt16LE(n.length, 26);
    parts.push(h, n, comp);
    const c = Buffer.alloc(46);
    c.writeUInt32LE(0x02014b50, 0);
    c.writeUInt16LE(20, 4);
    c.writeUInt16LE(20, 6);
    c.writeUInt16LE(0x0800, 8);
    c.writeUInt16LE(8, 10);
    c.writeUInt32LE(crc, 16);
    c.writeUInt32LE(comp.length, 20);
    c.writeUInt32LE(data.length, 24);
    c.writeUInt16LE(n.length, 28);
    c.writeUInt32LE(off, 42);
    central.push(c, n);
    off += 30 + n.length + comp.length;
  }
  const cd = Buffer.concat(central);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(central.length / 2, 8);
  end.writeUInt16LE(central.length / 2, 10);
  end.writeUInt32LE(cd.length, 12);
  end.writeUInt32LE(off, 16);
  fs.writeFileSync(out, Buffer.concat([...parts, cd, end]));
}

const version = JSON.parse(fs.readFileSync(path.join(dist, 'manifest.json'), 'utf8')).version;
const total = files(dist).reduce((n, f) => n + fs.statSync(path.join(dist, f)).size, 0);
console.log(`dist/: ${files(dist).length} files, ${(total / 1e6).toFixed(1)} MB (v${version})`);
if (args.has('--zip')) {
  const out = path.join(here, `blockit-chromebook-${version}.zip`);
  zip(dist, out);
  console.log(`${path.basename(out)}: ${(fs.statSync(out).size / 1e6).toFixed(1)} MB`);
}
