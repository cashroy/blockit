// block it. model worker: ONNX Runtime Web and the three int8 models, nothing
// else. The offscreen page (offscreen.js) starts it on the first crop and
// terminates it a few seconds after the last one: Chrome hands a stopped
// worker's memory back within about 2 s, where a closed offscreen page took
// about 30 s (S26). ORT itself (code + heap) is ~75 MB of the ~85 MB; the
// models add only a few MB, so each one loads only when the cascade asks.

import * as ort from './ort/ort.wasm.min.mjs';

const MODELS = {
  classifier: 'models/nsfw_mobilenet_v2_140_224.int8.onnx',
  detector: 'models/nudenet_320n.int8.onnx',
  checker: 'models/nsfw_checker.int8.onnx',
};

const sessions = {};
let base = null;

function session(name) {
  sessions[name] ??= ort.InferenceSession.create(base + MODELS[name], {
    executionProviders: ['wasm'],
    graphOptimizationLevel: 'all',
    enableCpuMemArena: false,
    enableMemPattern: false,
  });
  return sessions[name];
}

onmessage = async ({ data: m }) => {
  try {
    if (!base) {
      base = m.base;
      ort.env.wasm.numThreads = 1;
      ort.env.wasm.proxy = false;
      ort.env.wasm.wasmPaths = base + 'ort/';
      ort.env.logLevel = 'error';
    }
    const s = await session(m.name);
    const out = await s.run({ [s.inputNames[0]]: new ort.Tensor('float32', m.data, m.dims) });
    postMessage({ id: m.id, out: out[s.outputNames[0]].data });
  } catch (e) {
    postMessage({ id: m.id, error: String(e?.message ?? e) });
  }
};
