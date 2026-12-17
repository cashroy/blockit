// block it. app: the same pages on Windows and macOS (S24). Only words
// differ: on a Mac every text the pages put on screen is rewritten once, as
// it's added ("this PC" → "this Mac", Windows' admin prompt → macOS's).
"use strict";

const MAC = /Macintosh|Mac OS X/.test(navigator.userAgent);

// Longest first: the specific phrases before the plain "PC".
const MAC_WORDS = [
  [/and what it changed on this PC: SafeSearch, the browser locks and family DNS/g, "from this Mac"],
  [/Windows(?: will then| will)? asks? for an administrator's OK/g, (m) => m.replace("Windows", "macOS").replace("administrator's OK", "administrator's password")],
  [/Windows' Uninstall/g, "the uninstaller"],
  [/Windows' own text recognition/g, "macOS's own text recognition"],
  [/sign in to Windows/g, "log in to this Mac"],
  [/this Windows account/g, "this Mac account"],
  [/\(the app and the tray\)/g, "(the app and the menu bar)"],
  [/Windows PC/g, "Mac"],
  [/\bPCs\b/g, "Macs"],
  [/\bPC\b/g, "Mac"],
];

function macWords(s) {
  if (!s || !/PC|Windows|tray/.test(s)) return s;
  for (const [re, to] of MAC_WORDS) s = s.replace(re, to);
  return s;
}

if (MAC) {
  const fix = (node) => {
    if (node.nodeType === Node.TEXT_NODE) {
      const t = macWords(node.data);
      if (t !== node.data) node.data = t;
    } else if (node.nodeType === Node.ELEMENT_NODE) {
      const walk = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
      for (let n = walk.nextNode(); n; n = walk.nextNode()) fix(n);
      for (const el of node.querySelectorAll ? node.querySelectorAll("input[value]") : []) {
        const v = macWords(el.value);
        if (v !== el.value) el.value = v;
      }
    }
  };
  document.addEventListener("DOMContentLoaded", () => fix(document.body));
  new MutationObserver((list) => {
    for (const m of list) {
      if (m.type === "characterData") fix(m.target);
      else m.addedNodes.forEach(fix);
    }
  }).observe(document.documentElement, { childList: true, subtree: true, characterData: true });
}
