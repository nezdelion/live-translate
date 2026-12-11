# Design

## Context

- Requires `add-core-engine` implemented: `EngineHandle` (async commands, `subscribe()` for broadcast events with run id and sequence), serde API types, `lt-bootstrap` as the composition root.
- Host: GNOME on Wayland. Tray icons are shown only via the AppIndicator/KStatusNotifierItem extension (installed here). Other DEs (KDE, XFCE, Cinnamon) host StatusNotifierItem natively.
- Slint 1.19: `.slint` markup compiled by `slint-build`; event loop must run on the main thread; `slint::invoke_from_event_loop` posts closures from other threads; `run_event_loop_until_quit()` keeps running with no visible window.

## Goals / Non-Goals

**Goals:**
- GUI is a thin adapter over the engine API: no audio, platform, Gemini or config-file code in the UI crate.
- Tray implementation replaceable per OS behind a small trait.
- UI never blocks on engine work.

**Non-Goals:**
- Subtitle overlay window, theming beyond Slint's built-in styles, translations of the UI itself (English UI first; strings kept in one place for later i18n).
- Windows/macOS packaging (the code paths compile but are not shipped in this change).

## Decisions

### Threads and runtime

Main thread: Slint event loop. A tokio multi-thread runtime is created before the UI and owns the engine. UI callbacks (`on_start_profile`, `on_save_profile`, ...) spawn tasks on the runtime that call `EngineHandle`; results come back with `slint::invoke_from_event_loop` and update models. One task subscribes to engine events and forwards them the same way, batching transcript updates every 100 ms to keep the UI cheap.

### Presenter layer between engine and Slint

`lt-ui-slint` has two parts:
- `presenter/` - plain Rust, no Slint types: turns engine events/status into view state (`RunView`, `ProfileForm`, `DeviceRow`, tray state) and form input into engine commands; holds validation-error mapping. Unit-tested without a display.
- `slint_view/` - `.slint` files and glue that copies view state into Slint models and wires callbacks.

Profile forms are capability-driven: the presenter asks the engine for the capabilities of the provider behind the selected key and exposes per-field visibility flags; the Slint view only binds `visible` to them. New provider kinds therefore need no UI changes unless they add new option types.

A different GUI toolkit would reuse the presenter and replace only `slint_view/` and `tray/`. Alternative: put presenter logic in `.slint` callbacks - rejected, not testable and not reusable.

### Tray behind a trait

`trait Tray { fn set_state(TrayState); fn set_profiles(Vec<ProfileItem>, running: Option<String>); }` with menu actions delivered through a channel to the presenter.
- Linux: `ksni` (pure Rust D-Bus StatusNotifierItem; no GTK main loop needed, runs on its own thread). Tray host presence detected via `org.kde.StatusNotifierWatcher` on the session bus; absence triggers the window-only fallback.
- Windows/macOS: `tray-icon` (cfg-gated). On those OSes it needs the main-thread event loop; Slint's winit loop provides it. Not shipped in this change but kept compiling.

Alternative: `tray-icon` on Linux too - rejected: it requires a GTK event loop thread and libappindicator, extra native deps.

### Icons

Five tray states as embedded PNG/SVG icons (stopped, idle, translating, reconnecting, error); symbolic monochrome variants for GNOME. The `.desktop` file and app icon are installed by `live-translate --install-desktop` (writes to `~/.local/share/applications` and `~/.local/share/icons`), since there is no package yet.

### Single instance and activation

Local socket via `interprocess` crate (Unix socket `$XDG_RUNTIME_DIR/live-translate/ui.sock`, falling back to a `0700` directory under the user's cache dir when `XDG_RUNTIME_DIR` is unset; socket mode `0600`; named pipe on Windows). First instance listens; a second instance connects, sends `show-settings`, exits 0. A stale socket (connect fails) is removed and taken over.

Alternative: `single-instance` crate - only detects, cannot forward "show window". D-Bus name - Linux only.

### Launch at login

Linux: write/remove `~/.config/autostart/live-translate.desktop` with `Exec=<current exe path>` (+ `X-GNOME-Autostart-enabled=true`). Windows/macOS later (`auto-launch` crate). The option's state is read from the file's presence, not stored separately.

### Notifications

`notify-rust` on Linux (freedesktop notifications, pure Rust D-Bus), rate-limited per error kind (1/min) in the presenter. Click action "Open settings" routes to the Keys or Devices page.

### Licensing

Slint royalty-free license: About page shows the "Made with Slint" attribution. No GPL obligations for the app.

## Risks / Trade-offs

- [GNOME tray depends on an extension, and that extension has had memory leaks on this host] -> window-only fallback; tray updates are rate-limited (state changes only, tooltip cost at most every 5 s) to minimize D-Bus traffic to gnome-shell.
- [Slint on Wayland cannot raise its own window to front reliably] -> on `show-settings` use `show()` + xdg-activation token where available; acceptable if the window only appears without focus.
- [Hiding the last window could end the Slint loop] -> use `run_event_loop_until_quit()` and call `quit_event_loop()` only from Quit / fallback close.
- [Large transcript models slow the UI] -> cap at 50 lines per direction, batched updates.

## Migration Plan

Additive. `lt` CLI keeps working; both frontends share the same config file (serialized writes) and keyring. Each owns its own engine; the run lease from `add-core-engine` allows only one active run per user, so the tray shows a clear error if `lt run` is active (a shared engine/daemon is a possible later change).
