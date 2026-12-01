// block it. app: our own confirm dialog (S15: no browser confirm()).
// ask({ title, body, ok, cancel, danger }) -> Promise<boolean>.
"use strict";

function ask({ title, body, ok = "OK", cancel = "Cancel", danger = false }) {
  return new Promise((resolve) => {
    const back = document.createElement("div");
    back.className = "dialog-back";
    const box = document.createElement("div");
    box.className = "dialog";
    box.setAttribute("role", "alertdialog");
    box.setAttribute("aria-modal", "true");
    const h = document.createElement("h2");
    h.append(title, Object.assign(document.createElement("span"), { className: "red", textContent: "." }));
    h.id = "dialog-title";
    box.setAttribute("aria-labelledby", h.id);
    const p = document.createElement("p");
    p.className = "muted";
    p.textContent = body || "";
    const row = document.createElement("div");
    row.className = "btn-row";
    const no = Object.assign(document.createElement("button"), { type: "button", className: "btn small ghost", textContent: cancel });
    const yes = Object.assign(document.createElement("button"), { type: "button", className: "btn small " + (danger ? "primary" : "ink"), textContent: ok });
    row.append(no, yes);
    box.append(h, body ? p : "", row);
    back.append(box);
    const prev = document.activeElement;
    const done = (v) => {
      document.removeEventListener("keydown", key, true);
      back.remove();
      if (prev && prev.focus) prev.focus();
      resolve(v);
    };
    const key = (e) => {
      if (e.key === "Escape") { e.preventDefault(); done(false); }
      if (e.key === "Tab") {
        // Keep focus inside the dialog.
        const f = [no, yes];
        const i = f.indexOf(document.activeElement);
        e.preventDefault();
        f[(i + (e.shiftKey ? f.length - 1 : 1)) % f.length].focus();
      }
    };
    no.addEventListener("click", () => done(false));
    yes.addEventListener("click", () => done(true));
    back.addEventListener("pointerdown", (e) => { if (e.target === back) done(false); });
    document.addEventListener("keydown", key, true);
    document.body.append(back);
    setTimeout(() => no.focus(), 20);
  });
}
