# Tasks

Each group ends with fmt, clippy and unit tests green on Linux.

## 1. Platform and engine

- [ ] 1.1 `lt-e2e` and the end-to-end tests of `lt-cli` only on Linux; process tests of `lt-cli` split by system
- [ ] 1.2 `host.rs` shared, with the small functions per system; its tests are not tied to Linux
- [ ] 1.3 `capture.rs` out of `linux/audio.rs`, with its tests
- [ ] 1.4 `Features` in `DeviceBackend`, the engine and `EngineHandle`; `restore_passthrough`, `create`, `needs_setup`; tests with a fake backend without virtual devices
- [ ] 1.5 CLI: `lt setup`, `lt run`, hints; the editor on Windows; tests

## 2. Window

- [ ] 2.1 `ksni` only on Linux; tray of Slint behind `Tray` for the others
- [ ] 2.2 Launch at login behind one interface per system, with an injected place; `instance.rs` split by system where it has to be
- [ ] 2.3 Input of a row from all endpoints; test with an unmanaged sink as input
- [ ] 2.4 Window without virtual devices: no wizard, no creating choices, an empty window with the commands; tests for the first start, an existing profile and the last profile deleted

## 3. Finish

- [ ] 3.1 `cargo check --workspace --all-targets` for `x86_64-apple-darwin` and `x86_64-pc-windows-gnu`
- [ ] 3.2 fmt, clippy `-D warnings`, unit and end-to-end tests on Linux, `openspec validate add-platform-groundwork --strict`
