# Proposal

## Why

Day-to-day use is "switch translation on for this video / this call" - opening a terminal and typing `lt run` for that is too much friction. A tray app with a settings window makes profiles, devices and keys manageable without editing TOML, and lets the user switch profiles in two clicks.

## What Changes

- New GUI frontend `live-translate` (Slint) built only on the existing engine API from `add-core-engine` (no engine changes); the GUI can be replaced without engine changes. Provider editing goes through the engine's config draft API.
- Tray icon with state (stopped / idle / translating / degraded / error), profile list for one-click start and switch, stop, open settings, quit.
- Settings window: devices (create virtual sink / mic, persist flag, remove), providers (endpoint, model, prices; capabilities shown), keys (add for a provider, remove, verify - values never shown), profiles (create, edit, duplicate, delete; one or two directions, options shown according to the provider's capabilities), general (auto-start profile, launch at login).
- Live view in the settings window: per-direction state, last transcripts, usage and cost of the current run.
- Desktop notifications for fatal errors (invalid key, missing device) when the window is hidden.
- Single instance: launching again opens the settings window of the running instance.

## Capabilities

### New Capabilities

- `tray-app`: tray presence, menu, state indication, single instance, lifecycle (hide to tray, quit), launch at login, notifications.
- `settings-ui`: settings window for devices, providers, keys, profiles, general options and the live run view.

### Modified Capabilities

None. (Depends on `engine-api`, `profiles`, `virtual-devices`, `api-keys`, `translation-providers` from `add-core-engine`, which must be implemented first; no requirement there changes.)

## Impact

- New crate `crates/lt-ui-slint` (binary `live-translate`), depends on `lt-engine` and `lt-bootstrap` only (same as `lt-cli`).
- System build deps on Linux for Slint (winit/femtovg): `fontconfig-devel`, `freetype-devel`, `libxkbcommon-devel`, `wayland-devel` (present on this host).
- New dependencies: `slint`, `ksni` (Linux tray), `notify-rust`, `interprocess` (single-instance socket), `toml_edit` (provider edits in the config draft). `tray-icon` for Windows/macOS is deferred.
- Desktop integration files: `.desktop` file and icons; autostart entry in `~/.config/autostart/` when launch-at-login is enabled.
- GNOME shows tray icons only with the AppIndicator extension; without a tray host the app falls back to window-only mode.
- Slint licensing: royalty-free license with attribution in the About dialog.
