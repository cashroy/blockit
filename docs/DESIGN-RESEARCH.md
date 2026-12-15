# Design research (S22, 2026-12-16)

Why: the owner says the site still "looks AI coded, vibe coded". This is what
well-regarded minimalist product sites and apps do that makes them feel made by
people, what the usual generated-site tells are, and what we take for block it.
The direction itself is in [DESIGN.md](DESIGN.md).

How: each page below was read in full (text) and most were also opened in a
browser and measured (computed font, size, weight, letter-spacing). Read on
2026-12-16, so wording may have changed since. Linear (TLS error), Epic's
download page and buymeacoffee.com (HTTP 403 to fetchers) couldn't be read
this time; notes on those are from memory and marked as such.

## The sites

### Things (Cultured Code) — https://culturedcode.com/things/
- Hero is the app icon, the word "Things" and one sentence. One action:
  "Watch Introduction Video". Nothing else above the fold.
- Measured: system UI font (`ui-sans-serif, -apple-system`), H1 24 px / 400,
  section heads 36 px / 700, body 24 px. Background a very light grey-blue
  (#F2F5F7), text a soft near-black (#303336), not pure black.
- Shows the real app in real screenshots on every device. Icons only label
  sections, they never stand in for the product.
- Trust is earned with specifics: Apple Design Award, Mac App of the Year,
  a dozen named press quotes with the publication's name.
- Footer is plain: Products, Support, News (with a Status Board), Company.
- Take: one idea per screen; let the real product carry the page.

### Raycast — https://www.raycast.com
- H1 "Your shortcut to everything." (4 words). Sub 15 words. Primary
  "Download for Mac", then plain text links "Install via Homebrew" and the
  requirement line "macOS Tahoe and Apple Silicon required".
- Measured: Inter 64 px / 600, letter-spacing −1.28 px (−0.02 em), line-height
  1.0. Body 18 px. Near-black page (#07080A).
- Claims are numbers: "99.8% crash-free rate", a real keyboard shortcut
  (⌥⌘L), 25 named users with their roles.
- Take: tight negative tracking on big type; requirements stated plainly
  under the button; numbers instead of adjectives.

### Arc (The Browser Company) — https://arc.net
- Today the home page is a shutdown letter: "That's not an easy sentence to
  write." Dated timeline (3 steps), export steps per OS, an FAQ, about 40 team
  signatures.
- Take: plain first-person writing, dates, and signatures read as human more
  than any visual flourish. Honesty about bad news builds trust.

### Linear — https://linear.app (couldn't load today, TLS error; from memory)
- Known for: dark, very restrained palette, one accent; product UI shown big
  and crisp; tight Inter Display headings; a public changelog with dates.
- Take: a dated changelog is a strong "people work on this" signal.

### Vercel — https://vercel.com
- H1 "Vercel", one-line description, 9-word sub. Three numbered steps, a
  terminal block (`npx` command), products as text links with one line each.
- Pricing is exact: Hobby free, Pro "$20 monthly platform fee". Customer
  results with numbers ("cut serverless spend 90%").
- Take: a real command or a real file name is more convincing than a
  picture of one. Exact prices, even when the price is zero.

### Stripe — https://stripe.com
- H1 "Financial infrastructure to grow your revenue." Two buttons. Bento grid
  of real UI fragments (a billing card, a card form, a risk panel) over photos.
- Trust: "99.999% historical uptime", payments volume, named quotes with
  titles ("CTO, Xero").
- Take: UI fragments instead of icons. Every stat has a source or a year.
  (Stripe is denser and glossier than we want; we borrow the fragments idea.)

### Apple macOS — https://www.apple.com/macos/
- Short, rhythmic copy, one big product image per block, specifics pushed to
  footnotes ("Usage limits may apply."). A compatibility list near the end.
- Take: footnotes for fine print keep the main copy short without hiding
  anything. A plain "works on" list.

### Basecamp — https://basecamp.com
- Measured: Graphik 36 px / 800, letter-spacing −0.94 px (−0.026 em). Body
  16.5 px.
- Opens with "Tell me if this sounds about right." and a list of pains in
  plain words. A letter signed by the co-founder. Named staff. Sticker-style
  screenshots with a handwritten note: "This is what Basecamp projects look
  like".
- Footer has opinionated links ("Kill overkill", "Employee Handbook").
- Take: first person, opinions, a hand-written annotation on the product
  shot. Heavy headings with tight tracking, like ours.

### HEY — https://www.hey.com
- H1 "We finally fixed your email + calendar!" Sub names the competitors.
  One button, with "No obligation, no CC required." under it.
- One real screenshot per feature, one feature per row, never icon cards.
  Founder letter ("Hey everyone—") signed by name.
- Take: one feature per row with a real screen; a sentence of reassurance
  directly under the button.

### Teenage Engineering — https://teenage.engineering
- Measured: own font `te-20`, weight 100 (!), 13–16 px, lowercase nav
  ("product, instruments, audio, designs, store…"). Warm off-white #F0F0EF.
- Product page OP-1: one lowercase line ("the beauty of evolution.") over a
  huge product photo. Tiny spec labels, numbered tiles, a street address in
  the footer.
- Take: confidence through restraint and tiny precise labels. Specs as a
  table, not as marketing. Lowercase is part of the voice (as ours is).

### one sec — https://one-sec.app (closest category: a screen-time blocker)
- H1 "Cut your screen time in half", sub "Rewire your brain to hate
  scrolling." Buttons "Try in Chrome" / "Other devices →".
- Leans on science: 3 cited papers, "57% fewer app openings". Privacy stated
  plainly: "All intervention logic runs locally on your device"; footer
  "This site does not use cookies!"
- Blames the apps, not the user: "Social media is designed to keep you
  hooked."
- Take: never shame the user; say where the processing happens in one plain
  sentence; cite sources for any number.

### Opal — https://www.opalapp.com (from opal.so)
- H1 "Attention on autopilot." (3 words). Stats with a footnote on sample
  size (N=300,000). Store ratings and an Apple Design Award as trust.
- Take: if we show a number about users we must be able to footnote it. We
  can't yet (no telemetry by design), so we show measured engineering numbers
  instead.

### GeForce NOW download — https://www.nvidia.com/en-us/geforce-now/download/
- "Game on any Device". Two actions: "Launch on Browser" / "Download for
  Windows", then "View System Requirements". Per-OS sections (Windows, Mac,
  Chromebook, Linux with real shell commands, Steam Deck steps). Web-app
  install steps are numbered with a picture each.
- Take: per-platform pages with numbered, pictured steps (done for
  iPhone/Android). Show the actual command or file name.

### Epic Games download — https://store.epicgames.com/en-US/download (403 today; from memory)
- Big "Download" with the OS detected, other platforms underneath, then a
  short "what's in it" list and FAQ.

### Mullvad VPN — https://mullvad.net (privacy product, free-software ethos)
- H1 "Privacy is for the people". Then a short manifesto in plain paragraphs.
  The product UI (connected, location) shown real size.
- Take: a short point of view, written as prose, is human. Privacy stated as a
  belief, then backed with specifics.

### Signal donate — https://signal.org/donate/
- "Donate to Signal". One paragraph: nonprofit, "No ads, no trackers, no
  surveillance", what the money pays for (servers, bandwidth, development),
  "Thank you for your support!". Legal status line. No guilt, no progress bar.
- Take for /support: say what money pays for, say it's optional, say thanks.

### cashroy.github.io (the owner's own site, our identity)
- Full-screen red (#e10600) with a huge "cashroy" wordmark and an ink dot.
  Then white sections with big heavy heads ("Apps.", "Minecraft plugins.")
  and plain one-paragraph cards with tiny uppercase platform pills.
- Take: the red full-bleed wordmark is the most distinctive thing we own.
  block it. barely uses it today.

## What makes these feel made by people
1. **The real product is the picture.** Screenshots or faithful drawings of
   the actual UI, never abstract icons standing in for features.
2. **Numbers, names, dates.** "99.8% crash-free", "$20", "Dec 22, 2026",
   named people, real shortcuts, real file names.
3. **One idea per screen**, lots of space, few elements. Hierarchy from size
   and weight, not boxes and colour.
4. **Voice.** First person or a clear point of view, short sentences,
   opinions, admitting limits ("not an easy sentence to write").
5. **Tight display type**: heavy weights with −0.02 to −0.03 em tracking and
   ~1.0 line-height; body large (17–24 px) and calm.
6. **Restraint with colour.** One accent used for one job.
7. **Specifics in small print.** Requirements under the button, footnotes,
   spec tables, tiny labels.
8. **Asymmetry.** Left-aligned text, uneven columns, a label column beside
   content (TE, Apple). Not everything centred.

## AI / "vibe-coded" tells to avoid
- An eyebrow label above every heading ("— HOW IT WORKS").
- The accent dot or colour on *every* heading, so it stops meaning anything.
- Three or four identical cards, each an icon + 2-word title + one line
  ("Private / Any app / Light / Locked").
- Steps of exactly equal length, like a template.
- Vague superlatives and abstractions: "seamless", "powerful", "built to be
  trusted", "anywhere".
- Gradient or glow heroes, glassmorphism, floating blobs.
- Everything centred; everything in a rounded box; the same radius on all.
- Emoji bullets, sparkle icons, badge pills everywhere ("NEW", "FREE").
- A CTA band that repeats the hero.
- Copy that could describe any product (swap the name and it still works).
- Fake social proof or stats that can't be sourced.

## What our site had (before this redesign)
- Eyebrow + red dot on every section head; 4 identical icon "trust" cards;
  3 equal steps; 2 matching "mode" cards; a CTA band; hero line "Blocks
  explicit content, anywhere on screen." No picture of the product at all.
