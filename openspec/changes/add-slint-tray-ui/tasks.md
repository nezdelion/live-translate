# Tasks

## 1. Crate setup

- [ ] 1.1 Create `crates/lt-ui-slint` (binary `live-translate`) with `slint` + `slint-build`, tokio runtime on background threads, engine obtained from `lt-bootstrap`; verify `cargo run -p lt-ui-slint` opens an empty window and exits cleanly on close
- [ ] 1.2 Extend the workspace dependency-boundary test: `lt-ui-slint` depends only on `lt-engine` and `lt-bootstrap` of our crates; verify the test passes

## 2. Presenter (toolkit-neutral)

- [ ] 2.1 View-state types and reducers from engine events/status (run view with 50-line transcript caps, tray state by priority across directions, tooltip text incl. free tier and stopped); verify unit tests for the priority table, duplex mixed states, mixed-tier cost text, retained last outcome after missed events, and transcript cap
- [ ] 2.2 Form models for profiles (source/output picker filtering, mic ids as outputs), devices, providers, keys (env variable), general with mapping of engine validation errors to fields and capability-driven field visibility; verify unit tests (speed 4.0 highlights speed field; unknown key highlights key picker; key of a provider without voices hides voice and clears it; transcript-only provider hides output and speed; fixed language list disables free text; remote `ws://` endpoint highlights endpoint; provider requiring a source language shows the field; saved-but-stopped message; all verification outcomes mapped)
- [ ] 2.3 Notification rate limiter (1 per error kind per minute) and routing to pages; verify unit tests with paused clock

## 3. Single instance and desktop integration

- [ ] 3.1 Local-socket single instance with `show-settings` activation and stale-socket takeover; verify test: second process exits 0 and first receives the message; stale socket file is replaced
- [ ] 3.2 `--install-desktop` (desktop file + icons) and launch-at-login autostart file; verify files are written/removed in a temp `XDG_*` home in tests

## 4. Tray

- [ ] 4.1 `Tray` trait and `ksni` implementation (state icons, tooltip, profile list with running mark, Stop / Settings / About / Quit); verify manually on GNOME with AppIndicator: menu actions start/switch/stop profiles, icon changes on state
- [ ] 4.2 Tray host detection and window-only fallback with notice; verify by running with the AppIndicator extension disabled: window opens with notice, closing it quits
- [ ] 4.3 Desktop notifications for fatal errors with "Open settings" action; verify manually with an invalid key while the window is hidden

## 5. Settings window (Slint)

- [ ] 5.1 Window shell with pages, size/last page persistence in a UI state file (tray/notification page override), hide-to-tray on close; verify manually: close keeps translation running, reopen restores page and size
- [ ] 5.2 Run page (profile picker, Start/Stop, per-direction state, live transcripts, usage/cost); verify manually with a real run that transcripts appear within 500 ms and final usage shows after Stop
- [ ] 5.3 Devices page (list, create sink/mic, persist toggle, remove, inline errors, disabled create on unsupported platform); verify manually create/remove `video_in` and that removing a foreign device shows an error
- [ ] 5.4 Providers page (list with kind/endpoint/model/prices/availability/capabilities, add/edit/delete, refuse delete with keys) and Keys page (list with provider/tier/origin/result, provider picker, masked add/replace, remove, verify with progress); verify manually adding `gemini-proxy`, that the key value is never shown and the field clears after save
- [ ] 5.5 Profiles page (CRUD, duplicate, 1-2 directions, endpoint/language/voice/key pickers, speed/echo/gate/idle); verify manually creating profile `video` and duplex `call`, plus validation highlight for speed 4.0
- [ ] 5.6 General and About pages (auto-start, launch at login; Slint attribution); verify manually that auto-start runs the last profile and that a price change on the Providers page updates the tooltip cost

## 6. Integration

- [ ] 6.1 Single-instance + tray + window end-to-end: start app, start `video` from tray, switch to `call`, hide/show window, Quit while translating exits within 3 s; verify by timing Quit and checking no `live-translate` process remains
- [ ] 6.2 README section for the tray app (install desktop file, GNOME AppIndicator note, fallback mode); verify instructions on this machine
