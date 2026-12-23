# Proposal

## Why

Going from an empty config to a working translation takes six commands and knowledge of devices, keys, profiles, directions and endpoint names. Each missing piece is a separate error: no profile, no directions, no key value. Nobody will learn these options just to try the app.

## What Changes

- `lt setup` asks a few questions (key, my language, whether to translate my speech) and creates everything itself: virtual devices, the key, profile `main`, its directions and passthrough. It ends with what to pick in the messenger and offers to start.
- `lt run` without arguments in a terminal opens the setup when nothing could run yet, instead of failing.
- Hints for an empty config point to `lt setup`.
- README starts with `lt setup`; the other commands become fine tuning.
- Version 0.4.0.

The setup itself is one engine operation, so the UI wizard of `redesign-tray-ui` can use it.

## Capabilities

### Modified Capabilities
- `cli`: `lt setup`, `lt run` opening it, hints.
- `engine-api`: the setup operation.

## Impact

`lt-core` (request type), `lt-engine` (operation), `lt-cli` (questions), README. No config format change, no new dependency.
