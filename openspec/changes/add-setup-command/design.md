# Design

## Engine operation

`EngineHandle::set_up(Setup) -> Result<Vec<String>, ApiError>` returns warnings. `Setup` in `lt-core/src/api.rs`:

- `key: String`, `language: String`, `output: String` (a sink name);
- `speech: Option<Speech { language: String, microphone: String }>`; none: listening only.

It owns five objects by fixed names: devices `lt_listen` and `lt_speak`, profile `main`, directions `listen` and `speak`. It creates the missing ones and updates existing ones from the request; everything else in the config stays untouched. Steps, each using existing code (`devices::add`, `devices::edit_passthrough`, `mutate`):

1. Create missing devices, persistent, with passthrough and default original volume. On an existing device change the passthrough target only when passthrough is on: the user may have turned it off.
2. In one config save: `language`, `last_profile = main`, and profile `main` with `listen` and `speak`. On an existing direction only `input`, `target_language`, `key`, `output` and `enabled` are set; voice, speed and the rest stay. With `speech: None` an existing `speak` is disabled, not removed.

There is no rollback: every step is idempotent, so running the setup again completes it.

`output` is stored explicitly rather than left as the system default: a user may make "LT · App sound" the default output, and the translation would then feed itself. After changing headphones the user runs `lt setup` again.

## Questions

They live in `crates/lt-cli/src/setup.rs`. `Console` gets one new method, `line(prompt) -> io::Result<String>`, an error at end of input so a piped setup cannot loop forever, and `interactive() -> bool` (stdin is a terminal). Text is English like the rest of `lt`; translation comes with the UI.

The key is stored first and then checked, because the engine checks stored keys. The tier is therefore asked before the value. A rejected value stays stored until replaced; the next setup asks again.

The new value goes to the first key of the chosen tier; if there is none, to a new key named after the tier (`free`, `paid`) with provider `gemini`. A fresh config has both.

## When `lt run` opens the setup

Without a profile argument, in a terminal, and when no direction of any profile uses a key that has a value. One rule covers no profiles, an empty profile and keys without values. Disabled directions count as set up: that is the user's choice, not a missing setup.
