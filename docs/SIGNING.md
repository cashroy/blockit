# Code signing (SignPath Foundation, free)

> **Status 2026-12-16:** SignPath Foundation declined the application. Nothing below is in use until the owner picks another route (see ROADMAP "After S17").

Until the installer is signed, Windows SmartScreen warns on download and install ("More info → Run anyway"), and UIA can't read elevated windows (needs `uiAccess`, which needs a signed exe). SignPath Foundation signs open-source projects for free. block it. qualifies on paper: public repo, OSI licence (AGPL-3.0), released (v0.1.7).

**Applied 2026-12-14** (owner submitted the form; category Other, build system GitHub Actions, download URL left blank until a page mentions SignPath). Waiting for the approval email.

Check the form for the current details: their rules change now and then.

## Owner: sign up (about 15 minutes, on a PC)
1. Turn on two-factor sign-in for the `cashroy` GitHub account if it isn't on yet (SignPath requires it for everyone who can release).
2. Open **signpath.org** → *Apply* (open-source program) and fill in:
   - Project: **block it.**, repo `https://github.com/cashroy/blockit`, home page `https://cashroy.github.io/blockit/`.
   - Licence: AGPL-3.0-only. Third-party parts: NudeNet 320n (AGPL-3.0), GantMan NSFW model (MIT), OpenNSFW2 (BSD/MIT); all in the models zip of release `models-1`.
   - What gets signed: `blockit.exe`, `blockit-agent.exe`, `blockit-service.exe`, `blockit-tray.exe` and the `.msi`.
   - Roles: you as author, reviewer and approver (a solo project is allowed, but you approve each signing request yourself).
3. Accept their terms only after reading them (Claude must not accept them for you).
4. Wait for the approval email (days to weeks). Then tell Claude: "SignPath approved".

## Claude: after approval
SignPath signs only files built by a CI run it can trace (origin verification), so the release build moves to GitHub Actions:
1. Add `.github/workflows/release.yml` (runs on `windows-latest`, free for a public repo): install Rust + WiX 5, download `blockit-models.zip` from release `models-1`, `installer\build.ps1`, upload the unsigned files as an artifact.
2. Add the SignPath GitHub Action with the org id, project slug and signing policy from SignPath; the API token goes in a GitHub **secret** (the owner pastes it, Claude never sees it).
3. Sign the exes first, then build the MSI around them and sign the MSI (or sign both in one request).
4. Add the line SignPath asks for to the README and the site page: "Free code signing provided by SignPath.io, certificate by SignPath Foundation", plus a short code-signing policy (who can approve, what's signed).
5. Release the next version from the workflow; check that the file properties show a valid signature and that SmartScreen stops warning (the reputation builds up over the first downloads).

Costs: nothing (SignPath Foundation, GitHub Actions on a public repo). An EV certificate bought from a CA would cost money: don't.
