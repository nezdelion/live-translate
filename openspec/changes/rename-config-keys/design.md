# Design

## Context

Config structs in `lt-core/src/config.rs` are serde types with `deny_unknown_fields`; the same structs travel through the engine API to frontends. Field names equal TOML keys (no `#[serde(rename)]`). Nothing is released, and the only real config is the developer's own.

## Goals / Non-Goals

**Goals:**
- New TOML key names everywhere: code, tests, README, specs.
- Rust field names equal the new TOML keys, so code and file read the same.

**Non-Goals:**
- Aliases, a migration step, or a compatibility warning for old names.
- Renaming CLI flags (`--from`, `--to`, `--env`, `--speed`, `--gate-db`-style flags if any), engine types, or host endpoint kinds (`EndpointKind::Sink`/`Source` stay; they are audio-server terms).
- Any behavior, range or default change.

## Decisions

- **Rename the Rust fields, not `#[serde(rename)]`.** One name per concept across code, file and API; a rename attribute would keep the old name alive in code. Alternative (serde rename only) is smaller but leaves two vocabularies.
- **`DeviceKind::Sink` becomes `DeviceKind::Speaker`** (serialized `speaker`), CLI subcommand `add-speaker`. The PipeWire object created is still a null sink; prose that talks about the audio graph keeps saying "sink".
- **Old names rejected by the existing `deny_unknown_fields`** and serde's unknown-variant error. No custom message: the error already names the field, file and line, and the user is the only one with an old file.
- **Validation and CLI messages that name a config field use the new key name** (e.g. `playback_speed must be 0.5-3.0`), since the user fixes the file by that name.
- **`Direction::new(input, target_language, key)`** keeps its argument order; only names change.

## Risks / Trade-offs

- [A missed string literal keeps an old key in a message or test config] -> after the rename, `rg` for each old key as a TOML key (`^\s*<old>\s*=`) and in quotes over `crates/`, README and specs must return only intended hits (`source_language`, host endpoint kinds, prose about audio sinks).
- [The colleague's `feat/slint-tray-ui` and `feat/engine-passthrough` branches use the old names] -> they rebase after this lands; the colleague is told when it is committed.
- [The developer's config stops loading] -> convert `~/.config/live-translate/config.toml` by hand right after the commit; it holds no key values.
