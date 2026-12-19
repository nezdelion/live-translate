## 1. Config and validation (lt-core)

- [x] 1.1 `Direction` gains required `id` and `enabled` (default true, not written when true); load errors for a missing `id` name file and line. Tests: minimal direction, direction without id, disabled direction round-trips.
- [x] 1.2 Validation: drop the one-or-two count rule; id rules and uniqueness per profile; source uniqueness and both loop checks over enabled directions only; error paths use the direction id. Tests: duplicate id, empty profile, alternative directions on one input, enabling the alternative refused, loop through a virtual microphone ignored when one side is disabled.
- [x] 1.3 `api.rs`: direction `char` labels become `String` ids in events, warnings, status and usage; `DirectionState::Off`; status lists every direction of the running profile in profile order; status also lists usage of directions removed during the run; `set_direction_enabled` command. Remove `direction_label`.
- [x] 1.4 Update test configs, fixtures, README and `lt config edit` examples to carry ids.

## 2. Engine (lt-engine)

- [x] 2.1 Extract starting one direction from `run.rs::start` (key, warnings, output, capture, loop check, runner) and stopping one direction from halt (own cancel, immediate output flush, background teardown within the 2 s budget). Run keeps directions by id in profile order. Tests: run start unchanged for one direction.
- [x] 2.2 Partial start, per-direction `ensure` (disabled skipped; mixed start creates the managed device of the healthy direction) and loop check of a starting direction against running ones: a direction that cannot start reports `error`, the others run; start fails only when nothing is enabled or nothing starts. Tests: one direction with a missing output; profile with no enabled direction; mixed start; enabling a direction whose input is another's default output. Enabling a direction refused when a speaker passthrough closes a loop to its input.
- [x] 2.3 Per-direction change apply in `actor.rs::changed` (matched by id; unchanged untouched; changed restart; removed/disabled stop; added/enabled start; key/provider changes restart only their users; failed restart leaves others). Tests: language change of one row keeps the other's session and output uninterrupted (fake session count, no flush); disable/enable; key value change; failed restart; change queued during start.
- [x] 2.3a Key value replaced or approved: the store notifies the actor with the key name; directions using it restart or start. Tests: value replaced restarts only its users; approval starts a direction waiting for it.
- [x] 2.3b Run lease updated under the state lock when the running set changes. Test: another process cannot remove the key of a direction enabled during the run.
- [x] 2.4 Direction generation: notes carry `(id, generation)`, older ones dropped. Test: a late fatal of the torn-down session does not stop the restarted direction.
- [x] 2.5 Fatal errors stop only their direction; run ends when ≥1 enabled and all enabled are in error (any order, incl. disabling the last healthy one or a failed restart); all-off run stays active; a direction in error restarts on change or off/on. Tests for each.
- [x] 2.6 Usage segments per direction id (closed on key/provider change, priced by their own tier/provider), removed directions kept, fatal flag per direction in final usage. Segments freeze prices on close. Tests: paid then free; removed direction in final usage; provider removed after its segment closed keeps the cost; fatal flag survives restart.
- [x] 2.7 `set_direction_enabled` under the state lock; unknown profile/id; same value is a no-op; refused for another process's run. Tests.
- [x] 2.8 Provider edits restart only the directions using the provider; endpoint change stops them with approval needed. Test with two providers.
- [x] 2.9 Passthrough control set follows running directions; restart keeps a direction counted as translating. Tests: disabling `call_out` returns `lt_speak` to 100%; restart keeps `lt_listen` at the original volume.

## 3. CLI (lt-cli)

- [x] 3.1 Run output and usage summary use direction ids; exit 1 when the final usage has a fatal direction. Tests.
- [x] 3.2 `lt profiles enable|disable <profile> <id>`. Tests: success, unknown id (exit 1), other process's run (exit 3).

## 4. End-to-end (lt-e2e)

- [x] 4.1 Update e2e configs and A/B expectations to ids; rewrite the duplex fatal-error test: the healthy direction keeps playing, exit 1 after Ctrl+C.
- [x] 4.2 New e2e: three directions in one profile; changing the language of one keeps the others' output continuous (no gap in the fake's tone); disabling one stops only its output.

## 5. Checks

- [x] 5.1 `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, unit tests, `scripts/e2e`, `openspec validate add-independent-directions --strict`.
- [ ] 5.2 Manual: user adds ids to own `config.toml`; call plus video at once on real devices.
