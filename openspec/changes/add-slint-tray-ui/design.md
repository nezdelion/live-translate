# Design

## Context

- Requires `add-core-engine` implemented: `EngineHandle` (async commands, `subscribe()` for broadcast events with run id and sequence), serde API types, `lt-bootstrap` as the composition root.
- Host: GNOME on Wayland. Tray icons are shown only via the AppIndicator/KStatusNotifierItem extension (installed here). Other DEs (KDE, XFCE, Cinnamon) host StatusNotifierItem natively.
- Slint 1.19: `.slint` markup compiled by `slint-build`; event loop must run on the main thread; `slint::invoke_from_event_loop` posts closures from other threads; `run_event_loop_until_quit()` keeps running with no visible window.

## Goals / Non-Goals

**Goals:**
- GUI is a thin adapter over the engine API: no audio/device backends, Gemini or config-file I/O in the UI crate. Desktop integration (tray, notifications, autostart, single-instance socket) lives in its own UI modules. The only config-format code is the in-memory provider draft adapter (see "Config writes").
- Tray implementation replaceable per OS behind a small trait.
- UI never blocks on engine work.

**Non-Goals:**
- Subtitle overlay window, theming beyond Slint's built-in styles, translations of the UI itself (English UI first; strings kept in one place for later i18n).
- Windows/macOS: no packaging and no tray/IPC implementation in this change; the `Tray` trait and socket module are written so they can be added later. Only Linux is built and verified.

## Decisions

### Threads and runtime

Main thread: Slint event loop. A tokio multi-thread runtime (`rt-multi-thread`) is created before the UI; the engine is built synchronously inside the runtime context (`let _guard = runtime.enter(); lt_bootstrap::engine(&locations)?`) before the Slint loop starts, because bootstrap calls `tokio::spawn` and initialises the keyring. Tests with a paused clock use `tokio/test-util` as a dev-dependency, as `lt-cli` does. Slint's own `system-tray` feature is not enabled; `ksni` and `notify-rust` use the same zbus async backend as the keyring (checked with `cargo tree -e features -i zbus`). UI callbacks (`on_start_profile`, `on_save_profile`, ...) spawn tasks on the runtime that call `EngineHandle`; results come back with `slint::invoke_from_event_loop` and update models. One task subscribes to engine events (before any auto-start) and forwards them the same way, batching transcript updates every 100 ms to keep the UI cheap.

Config writes from the UI (profiles, providers, keys, devices, settings) run one at a time in a write queue: the next write starts only after the previous engine method returned, so the engine receives change notifications in the order the writes committed. Stop, status reads and Quit do not wait for this queue.

Run control (Start / switch / Stop from window, tray menu and auto-start) goes through one dispatcher task that sends commands to the engine in the order the user issued them. Each command gets a generation number; Stop is sent immediately even while an earlier Start is still pending (the engine actor cancels a pending start when Stop arrives), and replies to commands older than the latest one are dropped. Picking the profile that is already running is a no-op.

Event ordering: one reducer task applies events strictly in delivery order and owns the view state; only the publishing to Slint is batched (every 100 ms), so batching never reorders or drops events. Transcript fragments are tagged with their run id and dropped when it is not the current run. A `Lagged` delivery triggers `status()`; per-direction states, usage and the run id are replaced from the snapshot, open transcript lines are closed and a skipped marker is added. Snapshots requested after a write carry a request generation and replace the state only if no newer snapshot was applied (the engine may return equal `seq` for snapshots that differ after a rename or price change). Each `RunEnded` outcome is handled once per run id, so a late or repeated delivery cannot re-raise an error or a notification. The name of an ended profile comes from its `RunStarted` (kept by run id), never from the current selection.

### Presenter layer between engine and Slint

`lt-ui-slint` has three parts:
- `presenter/` - plain Rust, no Slint types: turns engine events/status into view state (`RunView`, `ProfileForm`, `DeviceRow`, tray state) and form input into engine commands; holds the page state (form, message, conflict or stale draft), form editing and pickers, save and approval results, and validation-error mapping. Unit-tested without a display.
- `app.rs` - wiring: runs engine calls on the runtime, delivers their results and presenter output to the page state, the tray and notifications, connects the window, the desktop and the single-instance socket, and re-renders.
- `slint_view/` - `.slint` files and glue that copies view state into Slint models and wires callbacks.

Profile forms are capability-driven: the presenter asks the engine for the capabilities of the provider behind the selected key and exposes per-field visibility flags; the Slint view only binds `visible` to them. New provider kinds therefore need no UI changes unless they add new option types.

A different GUI toolkit would reuse the presenter and replace only `slint_view/` and `tray/`. Alternative: put presenter logic in `.slint` callbacks - rejected, not testable and not reusable.

### Tray behind a trait

`trait Tray { fn set_state(TrayState); fn set_profiles(Vec<ProfileItem>, running: Option<String>); }` with menu actions delivered through a channel to the presenter.
- Linux: `ksni` (pure Rust D-Bus StatusNotifierItem; no GTK main loop needed, runs on its own thread). Tray host presence detected via `org.kde.StatusNotifierWatcher` on the session bus; absence triggers the window-only fallback.
- Windows/macOS: later, likely `tray-icon` (needs the main-thread event loop, which Slint's winit loop provides). Not implemented in this change.
- Host presence means the watcher's `IsStatusNotifierHostRegistered` is true and `ksni` registration succeeded. Close hides to tray only while the tray is available. If the host disappears while the window is hidden, the window is shown with the window-only notice and close then quits; a host appearing later is used only after a restart.

Alternative: `tray-icon` on Linux too - rejected: it requires a GTK event loop thread and libappindicator, extra native deps.

### Icons

Five tray icons as embedded PNG/SVG (stopped, idle - also used for starting, translating, degraded - reconnecting / source unavailable / output unavailable, error); symbolic monochrome variants for GNOME. The `.desktop` file and app icon are installed by `live-translate --install-desktop` (writes to `$XDG_DATA_HOME/applications` and `$XDG_DATA_HOME/icons/hicolor/...`, default `~/.local/share`), since there is no package yet. It is a one-shot command: it writes the files and exits 0 without starting the UI or contacting a running instance. `Exec=` values are quoted per the Desktop Entry spec (paths with spaces work).

### Single instance and activation

Local socket via `interprocess` crate. Lock and socket live in one fixed per-user `0700` directory, `<user cache dir>/live-translate/ui/` (`ui.lock`, `ui.sock`, socket mode `0600`), so processes with and without `XDG_RUNTIME_DIR` find the same owner. Uniqueness is per user (matching the engine's per-user run lease); parallel graphical sessions of one user share one instance.

Ownership is decided by an exclusive `flock` on `ui.lock` next to the socket, held for the life of the process. Only the lock owner removes a leftover socket file and binds. A process that cannot take the lock is a client: it connects (retrying while the owner is still starting), sends `show-settings`, waits for an `ok` reply sent after the window was shown and exits 0 - all within 2 s from its start; if no reply arrives it prints the reason and exits 1. A crashed owner releases the lock with its process, so the next start takes over.

Alternative: `single-instance` crate - only detects, cannot forward "show window". D-Bus name - Linux only.

### Launch at login

Linux: write/remove `$XDG_CONFIG_HOME/autostart/live-translate.desktop` (default `~/.config`) with quoted `Exec=<current exe path>` (+ `X-GNOME-Autostart-enabled=true`). Windows/macOS later (`auto-launch` crate). The option's state is read from the file: enabled when it exists and has neither `Hidden=true` nor `X-GNOME-Autostart-enabled=false`. A write error leaves the option off and is shown on the General page.

### Notifications

`notify-rust` on Linux (freedesktop notifications, pure Rust D-Bus), rate-limited per error kind (1/min) in the presenter. Both the `default` action (click on the body) and the "Open settings" button open the window on the kind's page; the reply is awaited off the Slint thread. Servers without action support, a dismissed notification and an unavailable notification service are ignored (the error stays visible in the app).

### Licensing

Slint Royalty-Free License 2.0, attribution option 2(a): the About page contains Slint's `AboutSlint` widget and is reachable from the tray menu (About) and from the window's page list (also in window-only mode). No GPL obligations for the app.

### Config writes with the current engine API

The engine API is used as is (no engine changes in this change); where it lacks a guarantee the UI narrows the gap and the residual limitation is listed under Risks.

- Profiles, keys, devices, settings: typed commands (`create_profile`, `update_profile`, `rename_profile`, `duplicate_profile`, `delete_profile`, `add_key`, `set_key_env`, `approve_key`, `remove_key`, `add_device`, ...).
- Providers: there are no typed provider commands, so the presenter edits providers through `export_draft()` / `apply_draft()`. A small adapter (`presenter/provider_draft.rs`, `toml_edit`) changes only the `[providers.<id>]` table in the draft text and sends it back with the original revision. The engine re-serializes the config on save, so comments and formatting of the file are not kept; the values of all other entries and the order of collections are. `StaleDraft` keeps the form and offers "Reload" (the user's input stays visible). The kind picker offers the kinds of existing available instances plus `lt_engine::config::GEMINI_KIND`; unavailable instances stay listed for viewing and fixing. The adapter also reads the top-level `last_profile` (used to preselect the Run page picker; ignored when that profile no longer exists).
- Lost-update guard for profiles: the form keeps the profile as loaded; before `update_profile` the presenter re-reads `profiles()` and, if that profile changed meanwhile (for example via `lt`), refuses with "changed elsewhere" and offers reload or overwrite.
- Load errors: a failing `profiles()` / `providers()` / `keys()` / `devices()` call shows the error with Retry on that page only, never an empty list or the first-run hint. The tray menu depends only on `profiles()` ("Config error - open settings" when it fails). Per-provider `details: Err` marks only that row. After a failed device create or remove the device list is reloaded, since the platform may have applied part of it.
- After each successful write the presenter re-reads the affected list and `status()`, so window and tray menu show renames, new profiles and price changes without restart. Changes made by `lt` in another process are picked up when the window is shown or the tray menu is rebuilt after a status change.

### Saving the running profile

`update_profile` / `rename_profile` / `apply_draft` return before the engine restarts the run, and events of the restart may arrive before the method returns. Before calling, the presenter records the current run id, the profile name, the change kind and the run-control generation, and from then on collects events for that profile:
- rename or price-only change: the run id is kept, no restart; reported as "saved" when the method returns;
- otherwise the `RunEnded` of the old run id is expected and is not a failure; a later `RunStarted` of the same profile with a new id -> "restarted with the new settings";
- an `Error` after the old run ended and before a new `RunStarted` of that profile -> "settings saved, profile stopped: <error>";
- a `Lagged` gap in between, or no outcome within 30 s -> "saved, restart result unknown" plus the current state from `status()`;
- a Start, switch or Stop issued by the user in between cancels the wait (the user's action defines the state).
The presenter never issues its own `start` after saving.

### Tray state and tooltip

Per direction the engine state maps to a tray level: Error (or a fatal last outcome) > Reconnecting / SourceUnavailable / OutputUnavailable (degraded) > Translating > Starting > Idle; no run -> Stopped. The icon shows the highest level over both directions; the tooltip text names that state, taking direction A on ties. Tooltip: `<profile> - <state> - ~$<cost>` with cost = sum of paid directions' `DirectionUsage.cost` from the latest `Usage` or `status()`, plus `+ free tier (data may be used by the provider)` when a direction uses a free key. A fatal outcome keeps the error icon with tooltip `<profile> - error: <message>` until a profile is started or settings are opened. Cost refreshes at most every 5 s; state changes update immediately.

Prices: the engine recomputes the current run's cost with the new prices (same run id). After a price save the presenter takes a fresh `status()` so window and tooltip show the recomputed cost even while idle.

### Run page transcripts

Per direction there are two lists, heard and said, each capped at 50 lines. A line holds the fragments of one direction and kind received between two `TurnEnd` events of that direction; fragments are appended to the open line as they arrive (shown without waiting for `TurnEnd`). The engine has no turn id, so an interrupted turn may continue in the same line - accepted. Lists are cleared when a new run starts; a `Lagged` gap closes open lines. The 500 ms budget is measured from receiving the event to the update of the Run page model (100 ms batching included) and is checked by a presenter test with a paused clock; the time for Slint to paint is not part of the budget. When the window is hidden, the model keeps updating and is shown as is when the window opens.

### Error notifications

Notifications are shown only while the window is hidden, once per failed attempt, then rate-limited 1/min per kind. For a start issued by the dispatcher the typed `start` reply of the current generation is the single source (the matching `Error` event is ignored); replies of cancelled or superseded commands, and `NoDefaultProfile` from auto-start, never notify. Fatal outcomes come from `RunEnded`. The profile name is the requested one, or "last profile" for `start(Last)` before the engine named it:

| Source | Kind | Page |
| --- | --- | --- |
| `RunEnded` Fatal `InvalidKey` / `PermissionDenied` | key | Keys |
| `RunEnded` Fatal `ModelConfig` / `Unsupported` | provider | Providers |
| `start` failure (missing device, audio server unavailable, other `ApiError` from tray or auto-start) | start | Run |
Recoverable `SourceUnavailable` / `OutputUnavailable` only change the tray state, no notification. The text names the profile and, for key errors, the key. A failed start also sets the tooltip error (same as a fatal outcome); it is cleared by the next start or by opening settings.

### Quit and shutdown

Quit (and close in window-only mode) stops accepting commands, waits for a config write in progress (within the same deadline), calls `engine.shutdown()` and waits at most 2.5 s in total. The final usage (from the `ShutdownReport.end`, or from the `RunEnded` already received when Stop came first; each run id once) and any `abandoned` work are written to the app log. The engine persists nothing more than that; a last-profile write still in flight may be lost, so auto-start then uses the previous last profile. Then the process exits with `std::process::exit(0)` without waiting for the runtime to drain, so a hanging close or key verification cannot exceed the 3 s limit. Tests run this in a child process.

### Devices page

Rows are merged by managed id from `DeviceList`: managed devices (`present`, `missing` - configured but not live, e.g. non-persistent after an audio server restart, `partial` - e.g. only `<id>_play` left), orphans (managed but not in config, Remove offered) and foreign endpoints (no Remove). A profile referencing a missing device keeps that selection, shown as "missing". Create is enabled on Linux; on other platforms (`devices()` returns an error) the list shows the reason and create is disabled. A failed create/remove/persist shows the engine message next to the action and reverts the toggle.

### Keys page

Verification state per key: not checked, checking, valid, invalid key, permission denied, model or configuration error, quota exceeded, network or TLS error, could not check (other provider error, unusable key - e.g. no value, unapproved, unknown provider kind), each with the sanitized reason; plus warnings from the report (same key under different tiers). Every successful config write from the UI and every reload that shows a change bumps a config generation; a verification report (and a voice catalog reply) started under an older generation is discarded for the keys whose key, provider or approval changed, which then show "not checked". A key whose value cannot be read shows "value unavailable" with the reason instead of an origin. A failed `check_keys()` shows its error once and ends the progress state. Replace and env edit/clear are separate actions (`add_key { replace: true }` keeps tier and env; `set_key_env`). Add requires a value or an env variable. Warnings returned by add/remove are shown. Replacing the value of a key used by the running profile shows "the running profile keeps the old value until restarted".

The value field uses Slint's password input; it is cleared after save, on cancel and when the window hides; the value is never stored in UI state, notifications or logs.

Endpoint approval: after saving a provider whose effective endpoints changed, the page lists the new session/REST endpoints (including "none" for REST) and its keys with Approve per key. Keys with `approved: false` show "needs approval" and Approve on the Keys page with the current endpoints; for an unknown provider kind Approve is disabled with the reason. Before `approve_key` the presenter re-reads `keys()` and `providers()`; if the key is gone, its provider changed, or the endpoints differ from those shown, it shows the current data and asks again. If the running profile uses the provider, the presenter sends Stop through the dispatcher before applying the endpoint change, so the engine's automatic restart cannot race the user's approval; the profile is started again only by the user.

### Profile forms

Validation errors from `ApiError::Invalid` are all shown: each is attached to the field whose path suffix matches (`profiles.<name>.<A|B>.<field>`, matched against the known profile name, so names with dots work), otherwise to the direction group or as a form-level message. A duplicate name (`Failed`) goes to the name field. An empty source is checked locally before save.

When the key of a direction changes, the presenter normalizes the direction to the new provider's capabilities: unsupported voice, echo and source language become unset/off, transcript-only providers get no output and speed 1.0, a target language outside a fixed list is cleared and must be chosen again; each cleared value shows a note. Voices are fetched per (provider, key, language) request; a late reply for an older selection is dropped; if the catalog cannot be loaded the picker offers only "Default" with the reason and a saved voice is kept. Provider rows show effective endpoints separately from the override fields, and editing only prices does not write endpoint fields.

### Window pages and auto-start

Page on open: explicit target (tray About, notification) > Profiles when there are no profiles > last page from the UI state file > Run. Size is clamped to the screen; a missing or corrupt UI state file falls back to defaults.

Auto-start: the owning instance, after subscribing, calls `start(Last)` once when `auto_start` is on. `NoDefaultProfile` leaves the app stopped without an error; `RunElsewhere` shows that another process (PID) runs translation, and the UI never stops a run it does not own. When auto-start is off, the Run page picker preselects the last profile.

## Risks / Trade-offs

- [GNOME tray depends on an extension, and that extension has had memory leaks on this host] -> window-only fallback; tray updates are rate-limited (state changes only, tooltip cost at most every 5 s) to minimize D-Bus traffic to gnome-shell.
- [Slint on Wayland cannot raise its own window to front reliably] -> on `show-settings` the window is shown and un-minimized, and focus is requested where the compositor allows (xdg-activation); appearing without focus is acceptable.
- [Hiding the last window could end the Slint loop] -> use `run_event_loop_until_quit()` and call `quit_event_loop()` only from Quit / fallback close.
- [Large transcript models slow the UI] -> cap at 50 lines per list, batched updates.
- [Current engine API has no conditional writes] -> the profile re-read guard and the approve re-check leave a short race with a concurrent `lt` edit; typed provider commands, conditional profile updates, a restart-result handle, typed start errors and a device-capability query would close these gaps and are candidates for a later engine change.
- [Key verification has no value identity] -> if another process replaces a key with a value of the same length, origin, provider and approval while Verify runs, the old result is shown for the new value; the engine exposes no value fingerprint. Re-run Verify after an external replacement; closed by the later engine change.
- [Tray host loss is only seen through the watcher] -> ksni reports a lost `StatusNotifierWatcher`, not the last host unregistering while the watcher stays; in that case the window-only fallback does not engage until restart. Accepted and narrowed in the tray-app spec: on GNOME the watcher and host live in the same extension.
- [UI-side ordering without engine operation ids] -> deferred to the engine change (review 3, R7–R13, R16): Providers may accept a revision its form did not load; a direct Save reply is matched by form, not by operation; re-picking a profile during a switch may be lost or restart once more; endpoint validation before Stop is not identical to the engine's, so an invalid URL may still stop the running profile; a snapshot-recovered run resets on the next event of a run id unknown before the snapshot; a show request keeps running after the activation reply timed out; list callbacks resolve rows by index against a refreshed list; the voice catalog survives a provider config change with the same selection. Conditional writes, operation ids on restarts and stable row ids close these.
- [Deferred after review 4] -> same root cause, same engine change: Add can still bind a key to endpoints changed by an external `lt` edit between the UI's provider read and the engine's add (needs a conditional add); a late `RunStarted` of the previous run can clear a pending restart mark during a rename in teardown; between a Quit click in ksni and the `TrayEvent::Quit` delivery, Verify and a queued Launch at login write may still run; a General read that passed its idle check can still restore a stale checkbox; a Stop summary can be dropped from the buffer before its log write registers; a fast Quit after an auto-started Stop logs the run as `ad-hoc`; a blocked logger can hold the process past the Quit deadline.
- [Deferred after review 6] -> Save-driven restarts are tracked by run-control generation, not by an engine operation id: if the user stops and restarts the same profile while a Save is writing, the real restart the engine queues is not marked, so Stop is hidden until the restart starts; a replacement Start that already passed its last closed check can still reach the engine after Quit (the engine shutdown then stops it); the self-expiring restart wait can hide Stop for a real restart delayed past its deadline. An engine restart handle closes all three.
- [Provider edits touch the config format] -> confined to `presenter/provider_draft.rs`, unit-tested on drafts with comments and unrelated sections; replaced by typed engine commands if they are added.

## Migration Plan

Additive. `lt` CLI keeps working; both frontends share the same config file (serialized writes) and keyring. Each owns its own engine; the run lease from `add-core-engine` allows only one active run per user, so the tray shows a clear error if `lt run` is active (a shared engine/daemon is a possible later change).
