# block it.

**Product name is "block it."**, all lowercase (even at the start of a sentence or heading), with the trailing period, written like the cashroy wordmark: the dot is in `--red`. In code identifiers, use `blockit` / `BlockIt`. The icon comes later from the owner, so use a placeholder (a red dot) until then.

Free, local, screen-based blocker for sexually explicit content on Windows. Works in any app, offline, very low resource use.

Read before working: `docs/ROADMAP.md` (what's next, one milestone per session), `docs/ARCHITECTURE.md` (design), `docs/RESEARCH.md` (why). `docs/HISTORY.md` holds the full notes of finished milestones: don't read it up front, grep it only when a task touches that area.

## Rules
- **Budgets are requirements**: background parts < 1% avg CPU, < 60 MB RAM, must be fine while gaming. Measure, don't guess.
- **Accuracy gate**: recall ≥ 99% per incident, FPR ≤ 1% (see ARCHITECTURE "Accuracy target"). No model ships without passing `tools/eval`. **Owner decision 2026-11-25:** there is no explicit eval set (the owner won't collect one), so pixel scanning runs on a **provisional** gate: FPR measured here, recall not measured. Never claim 99% recall until a real explicit set passes; a trusted person or an access-controlled academic set (e.g. LSPD) can supply it later.
- **Privacy**: no screenshots or screen text ever leave the device. Only counts/categories/timestamps/app names.
- **Style**: all UI uses `design/theme.css` (cashroy.github.io look: red #e10600, ink #0b0b0b, white, LT Superior, 900-weight headings, pill buttons, 20px cards with 1.5px ink borders).
- Rust core (`crates/`), Tauri UI (`apps/desktop`), Supabase backend, partner web in `apps/partner-web`.
- **Repo is private** until the owner says to open it. Never make it public or deploy anything that exposes the source.
- **Free tiers only** (GitHub, Supabase, Cloudflare Pages, Resend). Flag anything that would cost money.
- Windows first, macOS planned: keep OS code behind traits.
- **Commit automatically** whenever a logical chunk of work is done (no need to ask). Never push to a public remote.
- At the end of each session: tick the milestone in `docs/ROADMAP.md` as **one short line**, move its detailed notes and measurements to `docs/HISTORY.md`, put only still-open items in ROADMAP "Still open", commit, and **finish your reply with the exact prompt to paste into the next session**.
- **Progress bar**: when a milestone is finished, show overall progress in the reply as a 20-cell bar plus percentage, counted from the ☑ milestones in `docs/ROADMAP.md` (every `S…` entry counts as one, including S14b), e.g. `Progress: ███░░░░░░░░░░░░░░░░░ 14% (3/21 milestones)`.
