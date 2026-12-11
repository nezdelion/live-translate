# Proposal

## Why

The Python prototype (`translate.py`, `player.py`) proved the approach: capture audio from a PipeWire virtual device, translate it with Gemini Live Translate, play the result with pacing and time-stretch. It is a single-file CLI with hard-coded device names, keys in `.env` and Linux-only shell-outs, so it cannot host a tray GUI or grow to other platforms. This change builds the Rust foundation that every frontend (CLI now, Slint tray app next) will sit on.

## What Changes

- New Rust cargo workspace replacing the Python prototype as the product. The prototype lives in `prototype/` (git-ignored, local only) as a behavioral reference.
- Layered architecture: pure core domain, engine with a frontend-neutral command/event API, Gemini client, DSP, and platform backends behind traits. Linux/PipeWire backend first.
- User-defined virtual devices (create, remove, optionally persist across restarts) instead of the fixed `Translate-In` / `Translate-Free-In` / `Translated-Out` set.
- Profiles: named sets of one or two translation directions with per-direction options (source, target language, output, voice, speed, echo, API key, gate threshold, idle close). One profile active at a time; switching is live.
- Translation providers as config entries (kind, endpoint, model, prices) with declared capabilities; Gemini Live is the first kind, other engines (cloud speech-to-speech, local ASR+MT+TTS cascades, subtitles-only) can be added as new kinds without changing profiles, the engine API or frontends.
- Named API keys stored in the OS secret store with environment-variable fallback; each key belongs to a provider and carries a billing tier (paid / free) used for cost display.
- Translation sessions with the prototype's proven behavior: energy gate with pre-roll and hangover, idle close to stop billing, GoAway reconnect, fatal stop on auth errors, usage and cost accounting.
- Paced speech playback with base speed (for 1.5x / 2x video) and automatic catch-up time-stretch.
- Headless CLI (`lt`) over the engine API for devices, keys, profiles and running a profile; used for testing and scripting.

## Capabilities

### New Capabilities

- `virtual-devices`: listing audio endpoints, creating/removing user-defined virtual input sinks and virtual microphones, optional persistence across audio-server restarts.
- `profiles`: configuration file with devices, providers, key references and profiles; validation; active profile selection.
- `translation-providers`: provider entries (kind, endpoint, model, prices), endpoint safety, declared capabilities, validation of directions against them, provider-specific key check and voice/language lists.
- `api-keys`: named keys bound to a provider with billing tier, secure storage, env fallback, key verification without ever exposing key values.
- `translation-session`: one translation direction's lifecycle against Gemini Live Translate - gating, idle close, reconnect, error handling, transcripts, usage and cost.
- `speech-playback`: paced output of translated audio with base speed, catch-up, continuous output stream.
- `engine-api`: frontend-neutral control surface - commands (start, stop, switch profile, manage devices/keys/profiles) and events (state, transcripts, usage, errors).
- `cli`: command-line frontend over the engine API.

### Modified Capabilities

None (no existing specs).

## Impact

- New code: cargo workspace at repo root (`crates/*`, incl. `lt-bootstrap` as composition root), binary `lt`; provider docs in `docs/reference/`.
- Python prototype: kept in `prototype/`, excluded from git, not part of the build.
- New system build dependencies on Fedora: `pipewire-devel`, `clang-devel` (bindgen for PipeWire and Signalsmith bindings), a C++14 compiler.
- Config moves from `.env` + CLI flags to `~/.config/live-translate/config.toml`; keys move to the OS keyring (env vars `GEMINI_API_KEY`, `GEMINI_API_KEY_FREE` still honored as fallback).
- The Rust app persists devices in its own file `pipewire-pulse.conf.d/live-translate-devices.conf`; the prototype's `live-translate.conf` is left alone and removed by the prototype's own `teardown` when switching.
- One active translation run per user across processes (run lease); config changes from several processes are serialized.
