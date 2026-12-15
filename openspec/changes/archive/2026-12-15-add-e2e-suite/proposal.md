# Proposal

## Why

Tasks 9.3 and 9.4 of `add-core-engine` (video and duplex end-to-end runs) were planned as manual checks with a real key, but nearly everything they verify (routing, idle close and reopen, transcripts, usage summary, direction isolation) can be checked automatically against a real PipeWire graph and a local fake provider; a manual pass also covers only the happy path once. A one-off scripted run on 2026-12-12 already passed both scenarios, so the approach works and should become a repeatable suite that also walks the corner cases of every step.

## What Changes

- A dev-only end-to-end suite that runs the real `lt` binary as a subprocess. Each test gets its own private PipeWire graph (PipeWire, WirePlumber without hardware monitors, pipewire-pulse), its own config, state, data, runtime and temp directories, for tests that store keys a private session bus with its own unlocked GNOME Keyring, and network and PID namespaces: only loopback exists, and every process of the suite dies with the test runner. The user's audio devices and streams, config, keys, keyring and running `lt` are never touched, and no connection can leave the machine.
- A scriptable fake Gemini Live server on loopback: answers setup, translates each utterance into a tone whose pitch encodes the target language (and, when asked, the session number), emits transcripts and usage, and can be told per session to reject the key, deny permission, reject the configuration, never acknowledge setup, drop the connection, refuse upgrades, send GoAway, answer late or answer in one burst. It records what each session received, including the pitch of each input frame, so tests can tell which source fed which direction and in which order.
- Audio driven with `pw-play` and recorded by a small native helper (`lt-e2e-probe`), both pinned to their targets without fallback: test tones played into sinks, outputs and virtual microphones recorded, recordings checked for energy per frequency band, duration and silence.
- A happy-path chain from the first start (no config) through devices, keys, key check, profiles, a video run (idle close, reopen, Ctrl+C summary), a duplex run (routing isolation, per-direction usage) and cleanup.
- Corner cases for every step: the same command repeated with the same parameters, conflicting names and settings, drafts, a second process, provider errors, reconnect and GoAway, endpoints disappearing during a run, endpoint approval, persistence across an audio server restart (safe now: the server is private), and stop at awkward moments.
- `add-core-engine` tasks 9.3 and 9.4 point at the local video and duplex tests for behavior, plus one separate opt-in smoke with a real key that only confirms protocol compatibility with the real service.
- Bugs the suite finds in `lt` are fixed as part of this change, each with the failing end-to-end test as its regression test.

## Capabilities

### New Capabilities
- `end-to-end-testing`: the automated suite that verifies the shipped `lt` binary on a private audio server with a fake provider: isolation guarantees, fake provider behaviors, audio checks, the happy-path chain and the corner cases it must cover.

### Modified Capabilities
None. Behavior of `lt` is specified by `add-core-engine`; this change only verifies it. Where the suite finds `lt` behavior that `add-core-engine` leaves open (for example removing an unknown device), the choice goes to the user before either side changes.

## Impact

- New dev-only support crate `crates/lt-e2e` (sandbox, private audio server, private keyring, fake provider, audio helpers) and one end-to-end test target in `crates/lt-cli/tests/e2e/` (where Cargo provides the path of the built `lt` binary), marked `#[ignore]`; a separate `real_smoke` target for the opt-in smoke. The run command (`scripts/e2e`, which enters the network namespace) is documented in the README.
- Test-only runtime tools, all required (missing tools fail the suite, they do not skip it): `pipewire`, `wireplumber`, `pipewire-pulse`, `pactl`, `pw-dump`, `pw-play`, `dbus-daemon`, `dbus-send`, `gnome-keyring-daemon`, `unshare`, `ip`.
- `crates/lt-bootstrap/tests/dependency_rule.rs`: `lt-e2e` allowed only as a dev-dependency.
- Possible fixes in `lt-cli`, `lt-engine`, `lt-platform` when the suite finds defects; the scope of each fix is limited to what its failing test shows.
- `openspec/changes/add-core-engine/tasks.md`: 9.3 and 9.4 reworded.
- Not in scope: CI setup (separate change), translation quality, the user's own PipeWire (never restarted or changed).
