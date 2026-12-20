# Proposal

## Why

Profiles can be created and changed only by editing the config file in `$EDITOR` (`lt config edit`). Every other entity (devices, keys, passthrough, direction on/off) has its own command. Making a profile with two directions should not need hand-written TOML.

## What Changes

- `lt profiles add <name>` creates an empty profile.
- `lt profiles add-direction <profile> <id> --input <input> --language <lang> --key <key> [--output <output>]` appends a direction; other options take their defaults.
- `lt profiles set <profile> <id> [--input ...] [--language ...] [--key ...] [--output ...]` changes the given fields of one direction.
- `lt profiles remove-direction <profile> <id>` removes one direction.
- `lt run` ad-hoc flags are renamed the same way: `--from` to `--input`, `--to` to `--language`, `--out` to `--output` (breaking for scripts). One name per entity: `input`/`output` are endpoints, `language` is the target language, like the config fields.
- Optional top-level `language` in the config: my language. A new direction (`add-direction`, ad-hoc `lt run`) without `--language` takes it, unless it plays into an LT microphone (that one translates my speech for the other side and needs their language). Set with `lt config language <code>`. Existing directions keep their stored language. The setup wizard (`redesign-tray-ui`) stores the language it asks as `language`.
- Hints that say "create one with `lt config edit`" name `lt profiles add` instead.
- The engine already has `create_profile` and `update_profile`, with validation and the guard for a profile running in another process; the commands call them. The only engine change is the `language` setting.
- Not in this change: flags for voice, speed, echo, source language, gate threshold, idle close, and resetting the output to the default (all stay in `lt config edit`), reordering directions.

## Capabilities

### Modified Capabilities
- `cli`: profile create and direction commands, `lt config language`.
- `profiles`: my language.
