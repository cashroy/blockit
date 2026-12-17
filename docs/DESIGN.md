# block it. design direction

Written for S22 (2026-12-16) after [DESIGN-RESEARCH.md](DESIGN-RESEARCH.md).
Tokens live in `design/theme.css`; the public site's own rules in
`apps/partner-web/src/site.css`. This file says how to use them.

## The idea in one line
**A plain, confident tool made by one person, shown as it really is.** Red,
ink and white from cashroy; big heavy type; the real block card and real
settings instead of icons; numbers instead of adjectives; and a person's voice.

## What stays (the cashroy identity)
- Red `#e10600`, ink `#0b0b0b`, white. Tint `#fff4f3` only behind drawings and
  notes. Red is for one job per screen: the main button, the dot, or a mark
  in a drawing. Not all three at once.
- LT Superior; headings 900 with tight tracking; pill buttons; 20 px corners
  with 1.5 px ink borders on things you can hold (a drawing, a field).
- The wordmark "block it." with the red full stop, and the red-dot icon.
- The full-bleed red opening, like cashroy.github.io.

## What goes
- Eyebrow labels above headings. Use one only when a page has no other way to
  say where you are (none on the site today).
- A red full stop after every heading. Only the wordmark and the page's H1
  get it.
- Icon + title + one-line cards in a row. If something deserves a card it
  deserves a drawing or a sentence of real detail.
- The red "call to action" band that repeats the hero.
- Hover flips and lifts on things that aren't links.

## Type scale (site)
| Role | Size | Weight | Tracking | Line-height |
|---|---|---|---|---|
| Display (home H1) | clamp(48px, 8vw, 104px) | 900 | −0.045em | 0.95 |
| H1 (other pages) | clamp(42px, 6vw, 72px) | 900 | −0.04em | 1.0 |
| H2 | clamp(30px, 3.6vw, 44px) | 900 | −0.035em | 1.05 |
| H3 | 21px | 800 | −0.02em | 1.2 |
| Lead | clamp(19px, 1.9vw, 22px) | 400 | 0 | 1.5 |
| Body | 17px | 400 | 0 | 1.6 |
| Small / label | 14px | 400 or 700 | 0 | 1.45 |

- Measure: body text at most 34em wide; leads 30em.
- Numbers in specs use `font-variant-numeric: tabular-nums`.
- No all-caps except the footer column labels (13 px, 0.12em).

## Space and grid
- Spacing steps: 4, 8, 12, 16, 24, 32, 48, 64, 96, 144 px. Sections 96 px
  apart on desktop, 64 px on phones. Within a section use 24/32/48.
- Container 1200 px with 24 px sides (18 px under 720 px).
- 12 columns, 24 px gutter. The house layout is **label column + content**:
  heading in columns 1–5, content in 6–12 (asymmetric, left aligned). On
  phones it stacks.
- Text left aligned everywhere. Nothing centred except a single button on its
  own.

## Components
- **Header**: wordmark left; Download, How it works, Privacy, Support; "Sign in"
  pill right. 64 px tall, white, hairline under it. Phone: wordmark + Sign in.
- **Red opening** (home only): full-bleed red, white display H1, white lead,
  white pill button (ink text), a white text link, and a small white meta
  line. 
- **Row**: label column (H2 + 1–3 short paragraphs) beside a drawing.
  Alternate which side the drawing is on only if it helps the eye; keep the
  text column on the left by default.
- **Drawing**: inline SVG of our own real UI (block card, word box, dashboard)
  in ink lines on tint, framed with the 20 px ink border. Numbered red dots on
  the drawing match a numbered list in the text (annotations, not captions).
  Drawn from the real thing: same words, same button order.
- **Spec table**: a `<dl>` with a hairline between rows, label left (bold),
  value right, numbers tabular. This is where claims live, each with how it
  was measured. If we can't measure it, the row says so.
- **Download list**: one row per platform (logo, name, one line, spec in
  small type, action on the right). The row for this device is marked "Your
  device" in red. Not a grid of equal cards.
- **Steps**: numbered "Step 1…4" with a drawing each (phone pages), or a
  plain ordered list inside a disclosure (desktop install steps).
- **Note**: a short signed paragraph from the maker, on tint, no border.
- **Footer**: ink background, wordmark + one plain sentence, three link
  columns (Product, Project, Help), trademark lines in 13 px.
- **Buttons**: primary = red pill (one per screen); secondary = outline pill;
  everything else is a text link with an underline.

## Voice and copy
- Write like the maker talking to one person. Short sentences. Contractions.
  "I" for the maker on the support page and the note; "block it." or "it"
  elsewhere; "you" for the reader.
- Call it a **content blocker**, never a "porn blocker" (owner decision
  2026-12-16). Say "explicit" where it needs to be precise (images, text,
  categories).
- Specific beats general: name apps (Discord, Chrome, games), keys
  (Ctrl+Alt+Backspace), file names (`blockit-0.1.9-x64.msi`), numbers with
  how they were measured.
- Admit limits on the page that has them: recall isn't measured yet; phones
  can't run it; the installer isn't signed yet; the Mac app is in testing.
- Never shame the user. The block card's tone ("You've got this.") is the
  model.
- Banned words: seamless, powerful, effortless, robust, cutting-edge,
  revolutionary, unlock, supercharge, peace of mind, "built to be trusted",
  "anywhere", and any 99% claim (CLAUDE.md accuracy rule).
- Headings are statements, not labels: "One word gets a small box", not
  "Word blur".

## Do / don't
| Do | Don't |
|---|---|
| Show the real block card | Draw a shield or a lock icon |
| One red thing per screen | Red dots after every heading |
| Left-aligned text, a label column | Centre everything |
| Numbers with how they were measured | "Lightweight", "fast", "private" as bare adjectives |
| Say what it can't do yet | Hide limits in an FAQ |
| A list of platforms with specs | A grid of identical platform cards |
| A short signed note | A testimonial carousel or invented quotes |
| Plain ink drawings on tint | Gradients, glows, glass, stock photos, emoji |

## Plan: the desktop app and the dashboard (done in S23)
Done in S23 on branch `app-restyle` (one commit per step; notes in HISTORY). Kept as the record of what each screen should be.
Measure RAM before and after on the desktop app (budget in CLAUDE.md).

### Shared first
1. Move the site type scale, spacing steps and the spec-table / row / note
   styles that apply to apps into `design/theme.css` so all three surfaces
   share them; keep site-only layout in `site.css`.
2. Remove the eyebrow from `theme.css` defaults (keep the class for the block
   card's "BLOCKED" until step 9) and stop using the red full stop on section
   headings in both apps.

### Desktop app (`apps/desktop/ui`)
3. **Home**: replace stat tiles with one sentence of state ("Protection is on.
   12 blocks this week, none today.") and a spec-style list beneath (mode,
   partner, last sync). One red element: the status dot.
4. **Blocking / Settings pages**: turn groups of toggles into label-column
   rows (setting name and a one-line consequence on the left, control on the
   right), with hairlines instead of boxed cards.
5. **People**: show the partner as a person (name, what they can see, when
   they last checked in), with plain-language consequences on each switch
   ("Sam will be told if protection stops.").
6. **Block card page**: preview the real card at real size (render the same
   layout the agent draws), quotes as a plain list with the red rule, not
   cards.
7. **First-run setup**: one question per screen, left aligned, a plain
   sentence under each choice saying what happens; drop icons from the mode
   choice and use two short paragraphs.
8. **Copy pass**: apply the voice rules (banned words, contractions, name the
   keys and files), and say limits where they apply (e.g. "Phones can't run
   block it. yet").
9. **Block card (agent overlay)**: drop the "BLOCKED" eyebrow; keep the
   heading, body, quote and buttons; check the stacked buttons still fit at
   125 % and 150 % scaling.

### Dashboard (`/app`, `src/app.js`, `src/app.css`)
10. **Device list**: one row per person/device with state in words ("On ·
    checked in 2 min ago", "Needs updating") and a single red mark only for
    something that needs action; no icon tiles.
11. **Requests** (unblock, "This is wrong"): a plain card with the app name,
    the time and two pill buttons (Approve / Keep blocked), newest first.
12. **Weekly summary**: a spec-style table (blocks per day, streak) plus one
    sentence, instead of tiles; tabular numbers.
13. **Settings and pairing**: label-column rows like the desktop app; the
    pairing code in large tabular type with how long it lasts.
14. **Copy pass** with the same voice rules; check every empty state says
    what to do next in one sentence.
15. **Check** both at 375 px and desktop, light only, and re-run the S14b/S15
    lock and push tests.
