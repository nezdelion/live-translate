# Proposal

## Why

Once a messenger or player is set to the app's virtual devices, it hears nothing but translation: when the app is closed, translation is off, the provider does not answer, the money runs out or the app crashes, the call goes silent on both sides and the user has to switch devices back inside the messenger. While translation runs, the original is gone completely, so music, intonation and voices of a video are lost. The new UI (redesign of `add-slint-tray-ui`) is built around "set the messenger to LT devices once"; that only holds if the original audio passes through whenever there is no translation, and stays audible quietly under it when wanted.

Product rule (user, 2026-12-15): untranslated audio is better than silence, for the microphone too; a second of original voice reaching the other side is acceptable. Passthrough is therefore best-effort, without machinery that guarantees no original ever leaks.

The UI also needs to verify one key right after it is entered; today only all keys can be checked at once.

## What Changes

- A virtual speaker and a virtual microphone can have a **passthrough**: a loopback on the audio server between the virtual device and a named physical device, created, persisted and removed with the device. The speaker's original plays into the chosen headphones; the physical microphone feeds the virtual microphone. It works with the app closed, at full quality, without the engine in the audio path, and never falls back to another device.
- With no active translation the passthrough plays at 100%. While a direction translates, the engine sets the passthrough of the devices it uses to each device's **original volume** (default 15% for a speaker, 0% for a microphone). When translation is lost the passthrough returns to 100%: speech on the input left without translated audio for 4 s (no answer, hung or refused session, quota, money out), an error, a missing source or output, the run ended or failed.
- Original volume and the target change while running, without restarting the run.
- After a crash, the tray at start and `lt run` restore 100% unless another process holds an active run.
- Passthrough state per device in device status and as events, so the UI can say "the other side hears you without translation".
- `check_key(name)` and `lt keys check <name>`: verify one key.
- Not in this change: ducking (original louder between translated phrases), engine-side mixing, independent start/stop of one direction, routing other applications' streams automatically.

## Capabilities

### New Capabilities
- `audio-passthrough`: passthrough loopbacks, volume during and after translation, live changes, crash restore, status and events, CLI.

### Modified Capabilities
- `virtual-devices`: a speaker's original is not audible unless it has a passthrough.
- `speech-playback`: flush on stop concerns translated speech, not the original passthrough.
- `api-keys`: single-key check.
- `cli`: passthrough command, passthrough in device list, single-key check.
- `profiles`: the closed device field list gains `passthrough` and `original_volume`.

## Impact

- `lt-core`: `Device` gains `passthrough` and `original_volume`; validation; `PassthroughControl` port; `EventKind::Passthrough`; passthrough in `DeviceStatus`.
- `lt-engine`: per-device volume applier (latest wins); translating/lost from unanswered speech and direction states; periodic volume reconcile during a run; restore after a run guarded by the run lease; `affects()` ignores passthrough fields; `set_passthrough`/`remove_passthrough`; `restore_passthrough` under the state lock; `check_key`.
- `lt-platform` (Linux): `module-loopback` with strict-target properties in create, remove, recovery, list and the persistence file; volume via `pactl set-sink-input-volume` with a linear factor.
- `lt-cli`: `lt devices passthrough`, `lt keys check <name>`, passthrough in `lt devices list`.
- `lt-e2e`: shim allows the new `pactl` forms; loopback observed by properties; level checks by amplitude ratio.
- Applies on top of `rename-config-keys` (`speaker`, `input`, `env_var`) and is archived after it.
- The tray calling `restore_passthrough` at start belongs to the UI redesign change.
