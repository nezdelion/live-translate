## 1. Engine

- [x] 1.1 `lt-core/src/api.rs`: `Setup` and `Speech`; `lt-engine`: `EngineHandle::set_up` as in design.md. Tests for every `engine-api` scenario.

## 2. CLI

- [x] 2.1 `Console::line` and `Console::interactive`, in `Terminal` and in the test `Screen`.
- [x] 2.2 `crates/lt-cli/src/setup.rs` and `lt setup`: questions, result, start. Tests for every scenario of the setup requirements.
- [x] 2.3 `lt run` opens the setup; hints point to `lt setup`. Tests for both scenarios and update of the existing hint tests.
- [x] 2.4 e2e: `lt setup` with piped answers on a fresh sandbox (listening and speech), then the devices, their descriptions and `main` are checked and `lt run` reaches `waiting for sound`.
- [x] 2.5 README: Usage starts with `lt setup`; the other sections are fine tuning.
- [x] 2.6 Workspace version 0.4.0 and `Cargo.lock`.

## 3. Checks

- [x] 3.1 fmt, clippy `-D warnings`, unit tests, `scripts/e2e`, `openspec validate add-setup-command --strict`.
