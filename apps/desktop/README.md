# apps/desktop — settings app (Tauri 2)

Placeholder. Scaffolded in **S9**: password-gated settings, stats, streaks and
account pages, styled only with `design/theme.css`. Talks to `blockit-service`
over the named pipe (`blockit_core::ipc::UiToService`). Closed when not open:
it must cost nothing in the background.
