// block it. app: the "I'm struggling" support screen (S15). Calm, one
// quote at a time, a slow breathing guide. Works while locked. Pressing it
// is counted, and partners are told only when the owner allows it (count
// and time only).
"use strict";

let supportFrom = null;   // what to show again when closing
let breathTimer = 0;

async function openSupport({ fromCard = false } = {}) {
  supportFrom = !$("app").hidden ? "app" : !$("setup").hidden ? "setup" : "gate";
  $("gate").hidden = true;
  $("app").hidden = true;
  $("setup").hidden = true;
  const root = $("support");
  root.hidden = false;

  const quote = h("figure", { class: "support-quote" }, h("blockquote", {}, "…"));
  const told = h("p", { class: "hint" });
  const show = (r) => {
    const q = r && !isErr(r) ? r.quote : null;
    quote.replaceChildren(...[
      h("blockquote", {}, q ? `“${q.text}”` : "This moment will pass. You don't have to act on it."),
      q && q.attribution ? h("figcaption", {}, "— " + q.attribution) : null,
    ].filter(Boolean));
  };
  const breath = h("div", { class: "breath", "aria-hidden": "true" }, h("span", {}));
  const cue = h("p", { class: "breath-cue", "aria-live": "polite" }, "Breathe in");
  root.replaceChildren(
    h("div", { class: "brand setup-brand" }, "block it", h("span", { class: "dot" }, ".")),
    h("section", { class: "support" },
      h("span", { class: "eyebrow" }, "Right now"),
      h("h1", {}, "Take a breath", h("span", { class: "red" }, ".")),
      h("div", { class: "support-grid" },
        h("div", { class: "breath-wrap" }, breath, cue),
        h("div", { class: "stack" },
          quote,
          h("div", { class: "btn-row" },
            h("button", { class: "btn ghost small", type: "button", onclick: async () => show(await call({ type: "next_quote" })) }, "Another quote"),
            h("button", { class: "btn primary small", type: "button", onclick: closeSupport }, "I'm OK now")),
          h("p", { class: "hint" }, "Stand up, drink some water, step outside, or text someone you trust. Urges peak and fade within minutes."),
          told))));

  clearInterval(breathTimer);
  let inhale = true;
  breathTimer = setInterval(() => { inhale = !inhale; cue.textContent = inhale ? "Breathe in" : "Breathe out"; }, 5000);

  show(await call({ type: "struggling", from_card: fromCard }));
  const [c, rv] = await Promise.all([call({ type: "get_content" }), call({ type: "get_remote" })]);
  if (!isErr(c) && !isErr(rv) && c.struggling_notice && rv.enabled && rv.partners.length) {
    told.textContent = "Your partner was told you pressed this. Nothing else was shared.";
  }
}

function closeSupport() {
  clearInterval(breathTimer);
  $("support").hidden = true;
  if (supportFrom === "app" && draft) {
    $("app").hidden = false;
    render();
  } else if (supportFrom === "setup") {
    showSetup();
  } else {
    start();
  }
}
