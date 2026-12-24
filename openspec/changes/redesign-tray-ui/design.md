# Design

## Context

- Host: GNOME on Wayland with the AppIndicator extension. A tray icon cannot open a popup next to itself, and a window cannot raise itself without an activation token (hide and show brings it up where the compositor allows).
- Engine facts the UI must respect: one active profile; directions inside it are independent; `RunStatus` has no cause of a direction error and no transcript; passthrough link changes produce no event; a direction output of none means the system default.

## Goals / Non-Goals

**Goals:** the three tasks (video, call, several at once) without a terminal; one glance says what works and, if not, what to do.

**Non-Goals:** moving other applications' streams; several profiles at once; everything under "Later" in the proposal, which stays in `lt` and `lt config edit`.

## Decisions

### Setup operation

`Setup` gets `profile: String` (`lt setup` passes `main`) and `Speech` gets `passthrough: Option<bool>`: none keeps the state of an existing `lt_speak` and turns it on for a new one, as now; a value sets it. The device is created in the chosen mode, so the voice never leaks between two calls.

`speak` follows the chosen key only when it is new, when it used the same key as `listen` before, or when its key has no value. Otherwise it keeps its key: setting up headphones must not change who pays.

The rules of `lt-cli` needed by both frontends move to `lt-engine`: whether setup is needed (including a key that cannot be read now), and which stored key to use. A key pasted in the window never replaces a value that may still work: unlike `lt setup`, the wizard offers pasting next to a working key, and other profiles may use that key.

### Profiles share LT devices

All profiles use the same `lt_listen` and `lt_speak`, so the messenger is configured once. Their passthrough belongs to the device, not to the profile. The window therefore keeps the original next to the translation: when it starts a profile or changes the output of a row, it points the passthrough of the row's LT speaker to that output, if passthrough is on; likewise the passthrough of the LT microphone to the row's microphone. A failure is shown on the row; the translation is unaffected.

### Added translations own their device

"Add translation" for app sound creates speaker `lt_listen_<n>` with the user's name in the description ("LT · TV") and direction `listen_<n>`; `n` is the first free number. The row caption is that name. Two rows never share an input, so the engine rule against it is never met. When the row or its profile is removed, the device goes too, if no direction of another profile uses it. `lt_listen` and `lt_speak` always stay: messengers remember them.

"My voice" is offered only while the profile has no direction into `lt_speak`.

### One state table

The presenter computes one state per row from the direction state, the passthrough status and the clients; window, tray and notifications use it. Priority:

1. off;
2. stopped (no run);
3. error: cause from the event, or "Stopped with an error" when it was missed;
4. waiting for a device (source or output unavailable);
5. no answer (passthrough reason `translation lost`), with "the original is playing" only when the passthrough is linked with volume above 0;
6. reconnecting;
7. starting;
8. nothing connected (no clients of the LT device);
9. translating;
10. waiting for speech.

Tray icon: stopped when no run; attention when any row is in 3-5 or the voice goes out untranslated during a run; otherwise working.

### Untranslated voice

Shown when an LT microphone has a linked passthrough with volume above 0 and at least one client. Without a client nobody can hear it, and when nothing runs passthrough at 100% is the normal state, so without this condition the warning would never go away. It is shown at the top of the window, not on a row: the profile may have no microphone row.

### Staying in sync

The presenter subscribes first, then takes `status()` and `devices()`. `Lagged` or a new run id repeats both. While the window is visible or a run is active it re-reads `devices()` every 2 s, one request at a time. When a run ends, rows keep the last error until the next start.

### Cost

One number, the sum of `cost.estimate_usd` over the directions and `removed_usage` of the run status. The UI adds up engine estimates and never applies prices.

### Module layout

`presenter` (no Slint types, tested with the engine over fakes), `view` (Slint), `tray`, `app` (wiring). Texts are in one table, English and Russian, chosen by the system locale. LT device names are the same in both.

## Risks / Trade-offs

- [`lt run` of another profile leaves passthrough where the window put it] -> the original plays to the other output; `lt setup` or the window fixes it.
- [Setup runs partly and fails] -> it is idempotent; the wizard stays open with the error and a retry.
