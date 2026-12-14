// block it. offscreen page: the image cascade, as on the PC
// (blockit-detect::image::model::run_crops), with ONNX Runtime Web on one
// thread. Pre- and post-processing, thresholds and the vote are the PC's
// Rust code (engine.js); only the model runs here in JS.
//
// classifier (every planned crop) → detector (only when the classifier is
// unsure) → checker (only on a crop that would count) → vote per tab.

import { Engine } from './engine.js';
import * as ort from './ort/ort.wasm.min.mjs';

ort.env.wasm.numThreads = 1;
ort.env.wasm.proxy = false;
ort.env.wasm.wasmPaths = chrome.runtime.getURL('ort/');
ort.env.logLevel = 'error';

/** Frames are scanned at most this wide (CSS px of a laptop screen). */
const MAX_W = 1024; // the PC's first mip level <= 1024 wide (win.rs)
/** Clean-crop cache (model.rs): entries and lifetime. */
const CACHE_MAX = 64;
const CACHE_TTL_MS = 30_000;
/** Crops per scan; the rest wait for the next idle tick (plan.rs). */
const LATER_PER_TICK = 8;

const MODELS = {
  classifier: 'models/nsfw_mobilenet_v2_140_224.int8.onnx',
  detector: 'models/nudenet_320n.int8.onnx',
  checker: 'models/nsfw_checker.int8.onnx',
};

let E = null;
const sessions = {};
const cache = new Map(); // fingerprint → time
let lastKey = null;
let later = [];
const perf = { scans: 0, crops: 0, cached: 0, det: 0, chk: 0, ms: 0, maxMs: 0, decodeMs: 0 };

async function engine() {
  if (!E) E = await Engine.load(await (await fetch('blockit.wasm')).arrayBuffer());
  return E;
}

async function session(name) {
  sessions[name] ??= ort.InferenceSession.create(chrome.runtime.getURL(MODELS[name]), {
    executionProviders: ['wasm'],
    graphOptimizationLevel: 'all',
    enableCpuMemArena: false,
    enableMemPattern: false,
  });
  return sessions[name];
}

async function run(name, data, dims) {
  const s = await session(name);
  const out = await s.run({ [s.inputNames[0]]: new ort.Tensor('float32', data, dims) });
  return out[s.outputNames[0]].data;
}

const RANK = { clean: 0, weak: 1, positive: 2 };

/** One crop through the cascade; answers the judge's verdict and score. */
async function crop(e, rect, strictness) {
  const fp = e.call({ op: 'fingerprint', crop: rect }).key;
  const key = fp && `${fp}:${rect[2]}x${rect[3]}`;
  const now = Date.now();
  if (key && now - (cache.get(key) ?? 0) < CACHE_TTL_MS) {
    perf.cached++;
    return { verdict: 'clean', score: 0 };
  }
  perf.crops++;
  const p = e.call({ op: 'prep', kind: 'classifier', crop: rect });
  if (!p.ok) return { verdict: 'clean', score: 0 };
  const probs = Array.from(await run('classifier', e.tensor(p.len), [1, 224, 224, 3]));
  let j = e.call({ op: 'judge', probs, strictness });
  const cacheable = j.cacheable;
  let det, check;
  if (j.needs_detector) {
    perf.det++;
    const d = e.call({ op: 'prep', kind: 'detector', crop: rect });
    if (d.ok) {
      e.putInput(await run('detector', e.tensor(d.len), [1, 3, 320, 320]));
      det = e.call({ op: 'detections', tier: j.tier, placement: d.placement }).by_tier;
      j = e.call({ op: 'judge', probs, det, strictness });
    }
  }
  if (j.needs_check) {
    perf.chk++;
    // Prep again: the detector (if it ran) reused the shared input buffer.
    const q = e.call({ op: 'prep', kind: 'classifier', crop: rect });
    const c = Array.from(await run('checker', e.tensor(q.len), [1, 224, 224, 3]));
    // The checker's output has the classifier's five classes (MODELS.md).
    check = e.call({ op: 'judge', probs: c, strictness }).explicit;
    j = e.call({ op: 'judge', probs, det, check, strictness });
  }
  if (j.verdict === 'clean' && cacheable && key) {
    cache.set(key, now);
    if (cache.size > CACHE_MAX) cache.delete(cache.keys().next().value);
  }
  return { verdict: j.verdict, score: j.score, det, check };
}

async function decode(dataUrl, maxW = MAX_W) {
  const t = performance.now();
  // Same scale as the PC (win.rs): halve with 2x2 box averages (GPU mips)
  // until the frame is at most MAX_W wide, e.g. 1920x1080 -> 960x540.
  const bmp = await createImageBitmap(await (await fetch(dataUrl)).blob());
  let w = bmp.width;
  let h = bmp.height;
  const c = new OffscreenCanvas(w, h);
  const g = c.getContext('2d', { willReadFrequently: true });
  g.drawImage(bmp, 0, 0);
  bmp.close();
  let px = g.getImageData(0, 0, w, h).data;
  while (w > maxW && w >= 2 && h >= 2) {
    const nw = w >> 1;
    const nh = h >> 1;
    const out = new Uint8ClampedArray(nw * nh * 4);
    for (let y = 0; y < nh; y++) {
      const r0 = 2 * y * w * 4;
      const r1 = r0 + w * 4;
      let o = y * nw * 4;
      for (let x = 0; x < nw; x++) {
        const i = x * 8;
        for (let k = 0; k < 3; k++) {
          out[o + k] = (px[r0 + i + k] + px[r0 + i + 4 + k] + px[r1 + i + k] + px[r1 + i + 4 + k] + 2) >> 2;
        }
        out[o + 3] = 255;
        o += 4;
      }
    }
    px = out;
    w = nw;
    h = nh;
  }
  perf.decodeMs = performance.now() - t;
  return { px, w, h };
}

async function scan(m) {
  const t0 = performance.now();
  const e = await engine();
  const { px, w, h } = await decode(m.dataUrl);
  const moved = m.key !== lastKey;
  if (moved) {
    e.call({ op: 'gate', reset: true });
    later = [];
    lastKey = m.key;
  }
  e.setFrame(px, w, h);
  const g = e.call({ op: 'gate' });
  let crops;
  if (g.changed || m.full || moved) {
    const regions = m.full || moved ? [] : g.image_regions;
    const p = e.call({ op: 'plan', regions });
    crops = p.now;
    later = p.later;
  } else if (later.length) {
    crops = later.splice(0, LATER_PER_TICK);
  } else {
    return { block: false, more: false };
  }
  let verdict = 'clean';
  let score = 0;
  for (const r of crops) {
    const c = await crop(e, r, m.strictness);
    if (RANK[c.verdict] > RANK[verdict]) verdict = c.verdict;
    score = Math.max(score, c.score);
  }
  const v = e.call({ op: 'vote', key: m.key, verdict });
  const ms = performance.now() - t0;
  perf.scans++;
  perf.ms += ms;
  perf.maxMs = Math.max(perf.maxMs, ms);
  return { block: v.block, score, verdict, more: later.length > 0, ms };
}

let queue = Promise.resolve();
chrome.runtime.onMessage.addListener((m, _s, reply) => {
  if (m?.to !== 'offscreen') return false;
  if (m.t === 'scan') {
    queue = queue.then(() => scan(m).then(reply, (err) => reply({ error: String(err?.message ?? err) })));
    return true;
  }
  if (m.t === 'reset') {
    if (E && m.key) E.call({ op: 'vote', key: m.key, reset: true });
    if (!m.key || m.key === lastKey) lastKey = null;
    reply({ ok: true });
    return false;
  }
  if (m.t === 'probe') {
    // Debug (tests): every planned crop of one frame, numbers only.
    queue = queue.then(async () => {
      const e = await engine();
      const { px, w, h } = await decode(m.dataUrl, m.maxW);
      e.call({ op: 'gate', reset: true });
      if (m.prime) {
        e.setFrame(new Uint8ClampedArray(w * h * 4).fill(m.prime), w, h);
        e.call({ op: 'gate' });
      }
      e.setFrame(px, w, h);
      const g = e.call({ op: 'gate' });
      const p = e.call({ op: 'plan', regions: m.noRegions ? [] : g.image_regions });
      const out = [];
      for (const r of [...p.now, ...p.later]) {
        if (m.cascade) {
          out.push({ r, ...(await crop(e, r, m.strictness ?? 'standard')) });
          continue;
        }
        const pr = e.call({ op: 'prep', kind: 'classifier', crop: r });
        const probs = pr.ok ? Array.from(await run('classifier', e.tensor(pr.len), [1, 224, 224, 3])) : null;
        out.push({ r, probs: probs?.map((x) => +x.toFixed(3)), j: probs && e.call({ op: 'judge', probs, strictness: m.strictness ?? 'standard' }) });
      }
      reply({ w, h, regions: g.image_regions, out });
    });
    return true;
  }
  if (m.t === 'perf') {
    reply({ ...perf, loaded: Object.keys(sessions), heap: performance.memory?.usedJSHeapSize });
    return false;
  }
  return false;
});
