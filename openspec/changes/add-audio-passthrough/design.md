# Design

## Context

Virtual devices: a speaker `<id>` is a null sink captured through its monitor; a microphone `<id>` is a remap source over the null sink `<id>_play` that the engine plays translation into. Both are created with `pactl load-module` and persisted as `pulse.cmd` entries in `~/.config/pipewire/pipewire-pulse.conf.d/live-translate-devices.conf`; every module carries `live-translate.managed=<id>`. A run restarts when `affects()` says the config change touches what it uses.

Decisions taken with the user (2026-12-15): pass the original through the audio server, not through the engine, so it works with the app closed; the engine only sets the volume. Untranslated audio is better than silence, including the microphone; short leaks of the original are accepted. Passthrough is best-effort: no transactional guarantees, a repeated command or the next run repairs what a crash or a failed command left. Engine-side mixing stays a possible later fallback.

Spec reviews 1 and 2 (Astra) checked the server behaviour in a private PipeWire 1.6.12 / WirePlumber 0.5.19 graph; their results are used below.

## Goals / Non-Goals

Goals: no silence in a messenger or player set to LT devices when translation produces nothing; quiet original under translation; live volume and target change; nothing left at a low volume after a crash for long.

Non-goals: guaranteeing that no original frame leaks at transitions; transactional device changes; verifying that a target is physical hardware; ducking; mixing inside the engine; automatic routing of other apps' streams; acoustic echo cancellation.

## Decisions

### Loopback per device

- Speaker `<id>` with `passthrough = "<sink>"`: `module-loopback source=<id>.monitor sink=<sink>`.
- Microphone `<id>` with `passthrough = "<source>"`: `module-loopback source=<source> sink=<id>_play`; translation and the original mix in the null sink, the virtual microphone carries both.
- Both stream sides get `live-translate.managed=<id> live-translate.role=passthrough application.id=org.PulseAudio.pavucontrol node.linger=true node.dont-move=true node.dont-fallback=true state.restore-props=false`, and `latency_msec=30`. The `application.id` hides the streams from the list of apps in GNOME Settings, which skips only volume controls (by id), event streams and virtual streams; `media.role=event` would subject the original to the rules for notification sounds.

Measured in review 1: without `node.linger` the module disappears when its target is missing at load or goes away. With the set above the link appears when a late target arrives, disappears and returns with it, and a new stream starts at 100% (no restored volume). The native `libpipewire-module-loopback` and `pw-cli` alternatives are dropped: `pw-cli load-module` loads into its own client and would need a long-lived owner.

The loopback is loaded after the device's endpoints and unloaded before them. It is identified by its properties, never by a stored module or sink input index (review 2: indexes repeat after a server restart): the platform lists sink inputs / source outputs as JSON, picks the stream whose properties name this device and role, and uses its `owner_module`. Labels may come as numbers in JSON (`live-translate.managed=57`); parsing accepts both. `list` reports configured target, current volume (read from the server, unknown when the stream is missing) and link state: linked / waiting for target / missing. A passthrough stream with `live-translate.managed` of an id not in the config is an orphan like an orphan endpoint.

`ensure` (run start, device commands that already call it) makes the passthrough streams of each configured device match the config: exactly one loopback with the configured target, or none without passthrough. A missing one is created, one with another target is replaced, duplicates are unloaded; a loopback waiting for its target matches and is left alone. This is what repairs leftovers of a crash or a failed command.

### Target resolution

The audio server's policy (WirePlumber) resolves the target by name; review 2 showed it also matches `object.path`, and a number as an object serial. The product promise is "the stream goes to the node the policy resolves for this name, and never falls back to another one"; whether that node is physical hardware is not verified.

Validation of `passthrough`: non-empty, no quotes or backslashes, not all digits, not `off`, not `@DEFAULT_SINK@`/`@DEFAULT_SOURCE@`, not a monitor, not an endpoint of any managed device (including `<id>_play`). A device with a passthrough must not have an all-digit id (`52.monitor` resolves to object serial 52). When the target exists at set time it must be of the right kind (a sink for a speaker, a non-monitor source for a microphone); an absent target is allowed (headphones not connected yet) and shown as waiting.

### Feedback check

Audio a profile plays must not come back into its inputs. Follow every output of the profile (explicit, or the resolved default) through speaker passthroughs (`S` passes through to `H`, so audio in `S` reaches `H`); if any reached sink is the input of any direction of the profile (`input = "H"` captures `H`'s monitor), the profile is refused naming the path. Checked on profile save (explicit outputs only, the default is not resolved there), at run start with the resolved default, whenever the default output changes during a run (the existing re-check of strict routing: a direction whose default output would close the path stops playing and reports an error, and resumes when the default changes back), and before a live passthrough target change, which is refused if it would create such a path for the running profile.

A direction whose output is microphone `M` with passthrough from source `X` while its input is a different source is allowed but warned at run start and on a live target change ("on translation loss the virtual microphone carries `X`").

### Volume scale

Linear amplitude 0.0-1.0, shown as percent in CLI and UI. The platform passes a decimal factor (`0.150000`, `1.000000`) to `pactl set-sink-input-volume`; a `%` value would be on Pulse's cubic scale (review 1: `15%` gave 0.0034). Tests compare amplitude ratios against a 100% reference of the same signal, not `pactl` percentages and not the absolute presence threshold (15% of a test tone is below `PRESENT_MIN`).

### Which devices a run controls

For each direction with speech output: the speaker that is its `input`, and the microphone whose `<id>_play` is its resolved output (explicit or default). A transcript-only direction controls nothing (no translated speech replaces the original). A device controlled by several directions of the run takes `original_volume` while at least one of them translates, and 100% when none does.

### Translating or lost

One rule instead of per-phase timers. A controlling direction counts as translating from the run start, and as having lost translation while any of these holds:

- **unanswered speech**: let `t0` be the capture time of the first loud chunk (above the direction's gate) captured after the last non-empty translated audio received from the provider. The direction is lost when `now - t0 >= 4 s` and at least 2 s of loud chunks in total have been captured since the last answer, i.e. the user kept speaking and nothing came back. A clap, a cough or a short word followed by silence never triggers it; silence, idle close and a pause in a video never start it. Once lost this way, it stays lost until non-empty translated audio arrives (no flapping when the user pauses). Empty PCM, text, turn-complete messages and audio replayed from a previous session do not count as an answer. Covers no answer after setup, hung setup or reconnect, quota and other retried errors, a provider that accepts audio but returns nothing, and input already in the target language with echo off.
- it is in `Error`, `SourceUnavailable` or `OutputUnavailable` (translation cannot be heard); translated audio does not override these.
- the run stopped, failed, was cancelled while starting, or is switching to another profile (between runs the devices go back to 100%; the next run lowers them again).

The deadline (4 s after `t0`, once 2 s of loud input are counted) is checked by its own timer, independent of a pending provider send or session event, so a slow send cannot hide it. With no run, all passthroughs are at 100%. 4 s is a constant (user decision 2026-12-15: lose less speech, accept an occasional fallback on a slow answer); replaying the lost speech faster from a buffer is a possible later change.

### Applying volumes

One applier task per engine, separate from the actor: `stop`, `status` and `RunEnded` never wait for it. It holds the effective target per device (the saved `original_volume` while translating, 1.0 otherwise) and works latest-wins: a newer target replaces a pending one; a command still running finishes or times out, then the newest target is applied. Each `pactl` call has a 2 s timeout and the child process is killed and reaped on timeout.

While its run is active, the applier reconciles after every target change and every 5 s: it reads the actual factor of every managed passthrough stream and sets it when it differs from the target (the effective target for devices the run controls, 1.0 for all others, so a device left low by a previous run or freed by a default change is restored too). Factors are compared with a tolerance of 0.001 (Pulse rounds 0.15 to 0.149997; 0.004 against a target of 0 is corrected). This repairs a stream recreated by a server restart (same index, reset volume), a reappeared loopback and a failed earlier write without tracking server generations. A `Passthrough` event is published when a device's target changes and when its applied state changes (applied to failed, failed to applied), so a successful retry is visible.

After the run ends, restoring 100% is attempted in the background under the state lock and only while no other process holds an active run; a later attempt (retry every 5 s, until success, a new run or shutdown) checks the lease again, so a stale retry never overwrites another owner's volume. At shutdown the applier gets the existing 2 s deadline; devices left unrestored are named in the shutdown report, which `lt run` prints.

### Live changes

`set_passthrough(id, target: Option<String>, original_volume: Option<f64>)` (`None` keeps the current value) and `remove_passthrough(id)`. With an active run in another process that uses the device (the existing guard for device changes during a foreign run), both return `RunElsewhere` before touching anything. In the process that owns the run, or with no run:

- A volume change saves `original_volume` and updates the applier at once; during a fallback the effective target stays 1.0 and the new value applies when translation resumes.
- A target change: feedback check, unload the old loopback, load the new one, write config and persistence; the new stream starts at 100% and the applier sets the current effective target. On failure the old loopback and config are restored when possible and the error is reported; whatever is left is repaired by repeating the command or by the next `ensure`.
- A command is a no-op only when the config already holds the requested values and the graph already matches them (one loopback with that target, or none after `off`); otherwise it makes the graph match, as `ensure` does. Removing an absent passthrough with a matching graph succeeds without changes.

`affects()` ignores both fields.

### Restore after a crash

`EngineHandle::restore_passthrough()` takes the state lock, checks the run lease and, when no run is active, sets every managed passthrough stream to 100% before releasing the lock; run start takes the same lock, so a run cannot begin between the check and the writes. An unreadable lease counts as "a run may be active": nothing is changed. It is called by `lt run` before its run starts and by the tray app at start (wired in the UI change); other commands never call it, so `lt devices *` with a typo or `lt config` never touch volumes. A crash therefore leaves the last volume until the tray or a run starts again; `lt devices list` shows it.

### Status and events

`DeviceStatus` gains `passthrough: Option<PassthroughStatus { target, original_volume, volume: Option<f64>, target_volume, reason, applied, link }>`; `volume` and `link` are read from the server, `target_volume`, `reason` and `applied` come from the applier (no run: 1.0, reason "no run"). Available through `devices()` with or without a run, so a subscriber that lagged can rebuild the state. While another process holds the run, this process does not know that run's targets: `target_volume`, `reason` and `applied` are unknown and the status names the owner (profile and PID) from the run lease. `EventKind::Passthrough { device, target_volume, applied, reason }` (reason: translating / translation lost / no run / user change). The UI phrases a microphone at 100% during a run as "the original may be reaching the virtual microphone"; the engine cannot know whether a messenger records it.

### Single key check

`check_key(name) -> Result<KeyReport, ApiError>` with exactly one `KeyCheck` and the warnings that concern that key (shared value with another tier, env fallback); `NotFound` for an unknown name before anything else. Other keys are resolved from the store for the shared-value warning, never verified.

### Config schema

`rename-config-keys` closes the device field list (`id`, `kind`, `description`, `persist`). This change adds `passthrough` and `original_volume` to that list (MODIFIED requirement in `profiles`); it is archived after `rename-config-keys`.

## Known limitations (code review 1, accepted as best-effort)

Narrow races and leftovers that a repeated command, `ensure` or the 5 s reconcile repairs; not fixed to keep the applier simple:

- A volume write of a finished run already in flight can land after another process took the run lease; the new owner's next reconcile corrects it within 5 s.
- Changing a passthrough target while a run is still starting, or from another process while a run uses only other devices, can leave the running directions' routing guard on the old graph until their next default-output change or the next run.
- After an audio server restart, a foreign node that took the name of a non-persistent managed endpoint is not detected before a loopback is attached to it.
- A crash between unloading a loopback and rewriting the persistence file can leave the old passthrough in the file; the next device command or `lt devices reconcile` rewrites it.
- An error taking the state lock or reading the lease during a background restore is treated like a foreign run: nothing is written and the restore is not retried as a failure.
- `ensure` repairs loopbacks of fully present devices only, matches a speaker loopback by its target, and treats a leftover it cannot unload as removed.
- Device status may show a level or link of a leftover loopback with another target, and rounds levels below 1% to 0%.
- A target replaced before its write completes may publish no event for the intermediate target; levels in the snapshot are compared with the 0.001 read tolerance.
- `load-module`, `unload-module` and `info` calls of `pactl` have no 2 s timeout.
- After `off` and a new passthrough on the same device, a stale write completion can be taken for the new write once.
- Provider answers are not read while a send to the provider is blocked; an answer that arrives during a send held past the 4 s deadline does not prevent the fallback.
- If the server cannot be asked for the default sink at run start, the start-time loop check through the default output is skipped; the playback routing guard still keeps translation out of a looping default.
- With a passthrough stream on the server and the Pulse server unavailable, `lt devices list` and `reconcile` fail as a whole.
- `ensure` and a target change read `pw-dump` twice when nothing has to be created.
- Teardown waits for the capture handle to drop, but PipeWire destroys the capture stream on its own thread up to about 20 ms later, so the run lease can be released before the microphone is closed (code review 3).

## Risks / Trade-offs

- [Original leaks at transitions: first frames of a new loopback at 100%, a slow answer after 4 s of speech, switch between profiles] -> accepted product trade-off.
- [Speech shorter than 2 s that the provider never answers (or input in the target language with echo off) is lost entirely at 0% microphone volume; only continued speech brings the original back] -> accepted, avoids flapping on single sounds.
- [A provider answering later than 4 s triggers a fallback: the original at 100% overlaps the late translation for a moment] -> accepted; can become a setting later.
- [A GoAway shortly before an answer can push the answer past 4 s] -> about a second of original at 100%, accepted.
- [Crash leaves the last volume (0% microphone) until the tray or a run starts] -> the tray is usually autostarted; documented.
- [Target resolved by name also matches `object.path` of another node] -> documented; the UI picks targets from the device list.
- [A permanent microphone loopback keeps capture running; Bluetooth headsets may stay in the headset (HFP) profile and show the microphone indicator] -> manual check 6.1; if confirmed, passthrough of a Bluetooth microphone gets a warning in the UI.
- [`pactl` per change and a list every 5 s during a run, 10-50 ms each] -> negligible.
- [Acoustic echo: original from speakers reaches the microphone like translation does] -> unchanged; headphones advice stays in the UI.
