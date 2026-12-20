## 1. Implementation

- [x] 1.1 `lt-cli`: subcommands `add`, `add-direction`, `set`, `remove-direction` of `lt profiles`; flags only `--input`, `--language`, `--key`, `--output` (required on `add-direction` except `--output`); `set` without any of them is a usage error (exit 2).
- [x] 1.2 `lt-cli`: unknown direction id exits 1 naming it (`NotFound`, as in `enable`/`disable`); a duplicate id is rejected by the engine validation.
- [x] 1.2a `lt-cli`: rename ad-hoc `lt run` flags `--from`/`--to`/`--out` to `--input`/`--language`/`--output`; update tests and README.
- [x] 1.3 `lt-cli`: hints "create one with `lt config edit`" in `profiles list`, `run` and the `profiles` help name `lt profiles add`.
- [x] 1.4 README: profiles section shows the commands first, `lt config edit` for the other options.
- [x] 1.5 Workspace version 0.3.0.
- [x] 1.6 Tests in `crates/lt-cli/src/tests.rs` next to `profile_commands`: every scenario of the spec, including exit 3 with a lease of another process (as the existing enable/disable test does).

## 2. My language

- [x] 2.1 `lt-core`: `Config.language: Option<String>` (omitted when none), validation rejects an empty value naming `language`; `Settings.language`; engine `settings`/`set_settings` read and write it. Tests.
- [x] 2.2 `lt-cli`: `lt config language [<code>]`; `--language` optional on `profiles add-direction` and ad-hoc `lt run`: when omitted, output is a configured device of kind microphone -> exit 1 asking for `--language` (the other side's language); else `language` from settings; none -> exit 1 telling to run `lt config language <code>`. README. Tests for each spec scenario.
- [x] 2.3 `openspec/changes/redesign-tray-ui`: wizard stores my language as `language`.
- [x] 2.4 Workspace version stays 0.3.0 (same unreleased change).

## 3. Checks

- [x] 3.1 fmt, clippy `-D warnings`, unit tests, `scripts/e2e`, `openspec validate add-profile-commands --strict`.
