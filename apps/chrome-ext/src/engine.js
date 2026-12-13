// block it. engine: the PC's Rust detection code, compiled to WebAssembly
// (wasm/). One JSON request in, one JSON answer out; frames and tensors go
// through the module's memory without copies into JSON.
//
// Works in the extension (offscreen page, service worker) and in Node tests.

const enc = new TextEncoder();
const dec = new TextDecoder();

export class Engine {
  /** @param {BufferSource | WebAssembly.Module} bytes the .wasm */
  static async load(bytes) {
    const env = {
      bi_random: (ptr, len) => {
        // getRandomValues takes at most 64 KiB at a time.
        for (let o = 0; o < len; o += 65536) {
          const n = Math.min(65536, len - o);
          crypto.getRandomValues(new Uint8Array(e.mem.buffer, ptr + o, n));
        }
      },
    };
    const e = new Engine();
    const r = bytes instanceof WebAssembly.Module
      ? await WebAssembly.instantiate(bytes, { env })
      : (await WebAssembly.instantiate(bytes, { env })).instance;
    e.x = r.exports;
    e.mem = e.x.memory;
    return e;
  }

  /** Run one request (`{op, ...}`) and return its JSON answer. */
  call(req) {
    const b = enc.encode(JSON.stringify(req));
    const p = this.x.bi_alloc(b.length);
    new Uint8Array(this.mem.buffer, p, b.length).set(b);
    const n = this.x.bi_call(p, b.length);
    this.x.bi_free(p, b.length);
    const out = new Uint8Array(this.mem.buffer, this.x.bi_out_ptr(), n);
    return JSON.parse(dec.decode(out));
  }

  /** Hand over an RGBA frame (ImageData.data or similar). */
  setFrame(rgba, w, h) {
    const len = w * h * 4;
    const p = this.x.bi_alloc(len);
    new Uint8Array(this.mem.buffer, p, len).set(rgba.subarray(0, len));
    this.x.bi_frame(p, w, h); // the module owns it now
  }

  /** The tensor the last `prep` wrote (a copy: ORT keeps it). */
  tensor(len) {
    return new Float32Array(this.mem.buffer, this.x.bi_tensor_ptr(), len).slice();
  }

  /** Model output in (for `detections`). */
  putInput(f32) {
    const p = this.x.bi_input_f32(f32.length);
    new Float32Array(this.mem.buffer, p, f32.length).set(f32);
  }
}
