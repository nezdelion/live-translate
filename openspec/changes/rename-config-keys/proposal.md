# Proposal

## Why

Several `config.toml` keys are opaque or misleading. A direction's `source` (a device) and `target` (a language) read as a pair but name different kinds of things. `gate_db` and `idle_close` do not say what they control. `echo` hides what is echoed. There has been no release yet, so the names can change now without aliases or migration code, before the new UI is written against them.

## What Changes

- **BREAKING** Direction keys:
  - `source` -> `input`
  - `target` -> `target_language`
  - `echo` -> `echo_target_language`
  - `speed` -> `playback_speed`
  - `gate_db` -> `silence_threshold_db`
  - `idle_close` -> `close_after_silence_s`
  - `source_language`, `output`, `key`, `voice` unchanged.
- **BREAKING** Provider keys:
  - `endpoint` -> `session_endpoint`
  - `price_in` -> `price_input_per_min`
  - `price_out` -> `price_output_per_min`
  - `kind`, `rest_endpoint`, `model` unchanged.
- **BREAKING** Key entry: `env` -> `env_var`. `provider` and `tier` are unchanged.
- **BREAKING** Managed device kind `sink` -> `speaker`, and CLI `lt devices add-sink` -> `lt devices add-speaker`. `mic` and `add-mic` are unchanged.
  - Host endpoint kinds in `lt devices list` stay `sink`/`source`: they are audio-server terms, not config keys.
- Old names are not accepted. A config that still uses them fails to load with the existing unknown-field error, which names the file and line.
- Unchanged:
  - CLI flags such as `--from`, `--to`, `--env` and `--speed`;
  - engine behavior;
  - value ranges and defaults.
- Engine API types serialize with the same new names, since they are the config structs.
- The developer's own `config.toml` is converted by hand to the new names.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `profiles`: the config key names become part of the requirements (new requirements "Direction key names" and "Provider, key and device key names"); the NaN scenario uses `playback_speed`.
- `cli`: `lt devices add-sink` becomes `lt devices add-speaker`.
- `end-to-end-testing`: the repeated-command and concurrent-process requirements use `add-speaker`.

## Impact

- **lt-core** `config.rs`:
  - field names of `Direction`, `Provider`, `Key` and `DeviceKind::Sink`;
  - validation messages that name fields.
- **lt-engine**, **lt-gemini**, **lt-bootstrap**: field uses.
- **lt-cli**:
  - `devices add-speaker`;
  - the `show` output for managed kinds;
  - messages that name config keys.
- **Tests**: unit test configs, `crates/lt-cli/tests/e2e` and the real-key smoke.
- **Docs**: README examples and the `add-slint-tray-ui` change text if it names old keys.
- No dependency changes.
