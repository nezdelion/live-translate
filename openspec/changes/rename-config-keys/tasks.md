## 1. Core

- [x] 1.1 `lt-core/src/config.rs`: rename `Direction` fields (`input`, `target_language`, `echo_target_language`, `playback_speed`, `silence_threshold_db`, `close_after_silence_s`), `Provider` fields (`session_endpoint`, `price_input_per_min`, `price_output_per_min`), `Key::env_var`, `DeviceKind::Speaker`; default fns and doc comments follow
- [x] 1.2 Validation and other messages in lt-core that name config fields use the new names; unit test configs and asserts updated; add a test that each earlier key (and `kind = "sink"`) fails to load naming it

## 2. Consumers

- [x] 2.1 lt-engine, lt-gemini, lt-bootstrap, lt-platform: field and variant uses, test configs (`kind = "speaker"`, new direction/provider/key keys)
- [x] 2.2 lt-cli: `devices add-speaker` replaces `add-sink`; `show` prints managed kind `speaker`; messages and help naming config keys; `src/tests.rs` configs
- [x] 2.3 `crates/lt-cli/tests/e2e/**` and `tests/real_smoke.rs`: commands and configs use new names

## 3. Docs and specs

- [x] 3.1 README: config examples and commands use new names
- [x] 3.2 `openspec/changes/add-slint-tray-ui`: replace old key names if it names any
- [x] 3.3 `rg` sweep for leftover old keys in `crates/`, README, `openspec/specs` (only intended hits remain); `openspec validate rename-config-keys --strict`

## 4. Verification

- [x] 4.1 `cargo fmt --check`, `cargo clippy --workspace --all-targets -D warnings`, `cargo test --workspace`
- [x] 4.2 `scripts/e2e` passes
- [ ] 4.3 Convert the developer's `~/.config/live-translate/config.toml` to the new names and check `lt profiles list` loads it
