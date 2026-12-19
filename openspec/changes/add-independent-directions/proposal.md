# Proposal

## Why

The new main screen (`redesign-tray-ui`) is a flat list of the active profile's directions: a call translated both ways, a video translated for the TV, maybe more, all at once, each row switched on and off and edited on the fly (language, provider, key). Today a profile holds one or two directions labelled A and B, and any change to the running profile restarts all of it: switching the language of the TV row cuts the call for a second, and a rejected key on one row stops every row. A row in the UI needs a stable identity, an on/off switch, and changes that touch only that row.

## What Changes

- A profile holds any number of directions (including none). Each direction has a user-given `id`, unique in the profile, that replaces the A/B labels in events, status, CLI output and validation messages. Ad-hoc runs use the id `adhoc`.
- A direction has `enabled` (default true). A disabled direction is kept in the profile and does not run; status shows it as `off`.
- Saving the running profile applies the change per direction: unchanged directions keep running without interruption, changed ones restart, removed or disabled ones stop, added or enabled ones start. A key or provider change restarts only the directions that use it.
- A fatal error (key rejected, permission denied, bad session config) and a start failure stop only their direction. The run ends by itself only when no enabled direction is left running.
- Source uniqueness and feedback-loop checks consider enabled directions only, so two alternative directions on one input can be kept and switched.
- New command `set_direction_enabled(profile, id, enabled)` and CLI `lt profiles enable|disable <profile> <id>`.
- Not in this change: switching profiles without restarting shared directions, several active profiles, connected applications per device (`add-device-clients`).

## Capabilities

### Modified Capabilities
- `profiles`: profile structure (ids, `enabled`, any count), validation, source validation over enabled directions, editing a running profile per direction.
- `engine-api`: `off` state and direction ids in events and status, start that partly fails, direction switch command.
- `translation-session`: fatal errors stop the direction, not the profile.
- `cli`: direction ids in run output, enable/disable commands, exit code after a direction failure.
- `audio-passthrough`: a disabled direction controls no device.

## Impact

- `lt-core`: `Direction` gains `id` and `enabled`; validation; `char` labels in `api.rs` become `String` ids; `DirectionState::Off`; new command.
- `lt-engine`: run keeps directions by id; per-direction start, stop and restart inside one run (own cancel signal, own output flush); `affects()` becomes per direction; run end when no direction is left; passthrough control set follows running directions.
- `lt-cli`: labels, `lt profiles enable|disable`, exit code.
- `lt-e2e` and tests: configs gain ids, A/B expectations become ids.
- Breaking config change (no release yet, no migration): every direction needs an `id`; the user's own `config.toml` gets ids once by hand.
- Applies on top of `add-audio-passthrough` and is archived after it.
