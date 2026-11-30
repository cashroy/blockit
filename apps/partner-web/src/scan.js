// Scans a QR code with the phone camera, on the phone (nothing is uploaded).
// Uses the browser's BarcodeDetector where there is one (Android Chrome),
// else jsQR (Apache-2.0, loaded only when needed).

import { h } from './ui.js';

export const canScan = () => !!navigator.mediaDevices?.getUserMedia;

// Resolves with the decoded text, or null if the person closes it.
export function scanQr() {
  return new Promise((resolve) => {
    const video = h('video', { playsinline: true, muted: true, autoplay: true, class: 'scan-video' });
    const status = h('p', { class: 'small' }, 'Point the camera at the QR code on the PC.');
    let stream = null;
    let done = false;
    let timer = null;
    const finish = (value) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      stream?.getTracks().forEach((t) => t.stop());
      overlay.remove();
      resolve(value);
    };
    const overlay = h('div', { class: 'scan', role: 'dialog', 'aria-label': 'Scan a QR code' },
      h('div', { class: 'scan-box' }, video, status,
        h('button', { class: 'btn', onclick: () => finish(null) }, 'Cancel')));
    document.body.append(overlay);

    (async () => {
      try {
        stream = await navigator.mediaDevices.getUserMedia({ video: { facingMode: 'environment' }, audio: false });
      } catch {
        status.textContent = "Camera not available. Allow camera access, or type the code instead.";
        return;
      }
      if (done) return stream.getTracks().forEach((t) => t.stop());
      video.srcObject = stream;
      await video.play().catch(() => {});

      let detect;
      if ('BarcodeDetector' in window) {
        try {
          const bd = new window.BarcodeDetector({ formats: ['qr_code'] });
          detect = async () => (await bd.detect(video))[0]?.rawValue ?? null;
        } catch { /* fall back */ }
      }
      if (!detect) {
        const { default: jsQR } = await import('jsqr');
        const canvas = document.createElement('canvas');
        const ctx = canvas.getContext('2d', { willReadFrequently: true });
        detect = async () => {
          const w = video.videoWidth;
          const hgt = video.videoHeight;
          if (!w || !hgt) return null;
          const scale = Math.min(1, 640 / Math.max(w, hgt));
          canvas.width = Math.round(w * scale);
          canvas.height = Math.round(hgt * scale);
          ctx.drawImage(video, 0, 0, canvas.width, canvas.height);
          const img = ctx.getImageData(0, 0, canvas.width, canvas.height);
          return jsQR(img.data, img.width, img.height, { inversionAttempts: 'dontInvert' })?.data ?? null;
        };
      }
      const tick = async () => {
        if (done) return;
        let text = null;
        try { text = await detect(); } catch { /* next frame */ }
        if (text) finish(text);
        else timer = setTimeout(tick, 200);
      };
      tick();
    })();
  });
}
