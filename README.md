# live-translate

Desktop app that captures audio from a virtual device (or a microphone), translates it with
Gemini Live Translate and plays the translated speech to an output device or a virtual
microphone. Supports two directions at once for calls.

## Usage

`lt` keeps its config in `~/.config/live-translate/config.toml` and key bindings in
`~/.local/state/live-translate/keys.toml`. Key values never go to either file: they are kept
in the system secret store (GNOME Keyring, KWallet) or read from an environment variable.
`lt --help` and `lt <command> --help` list every option.

### Devices

A virtual sink is an output that applications (a video player, a call app) play into; the
translator listens to it. A virtual microphone is an input that call apps record from; the
translator speaks into it.

```sh
lt devices add-sink video_in --description Video-In --persist
lt devices add-mic call_mic --description Translated-Mic
lt devices list
```

`--persist` recreates the device when the audio server restarts (it writes
`~/.config/pipewire/pipewire-pulse.conf.d/live-translate-devices.conf`); without it the device
lives until the next restart and is recreated when a profile starts. `lt devices list` also
shows the audio endpoints of the system, which are the names `--from` and `--out` accept.

### Providers and keys

```sh
lt providers list
lt providers show gemini
lt providers voices gemini ru
lt keys add work --tier paid
lt keys add trial --tier free --env GEMINI_API_KEY_FREE
lt keys list
lt keys check
```

`lt keys add` reads the value from a hidden prompt (or from stdin when piped, for example
`pass gemini | lt keys add work --tier paid`); no argument ever takes a key value. With
`--env VAR` and an empty value the key uses only the environment variable. The fresh config
has keys `paid` and `free` that read `GEMINI_API_KEY` and `GEMINI_API_KEY_FREE`.

Free-tier keys cost nothing, but the provider may use the data to improve its products: do
not send private audio through a free key.

Providers (endpoint, model, prices) are edited with `lt config edit`. After an endpoint
changes, keys of that provider stop working until you approve them for the new endpoint:

```sh
lt keys approve work
lt keys set-env work GEMINI_API_KEY
```

### Profiles

A profile is one direction (for example a video in a foreign language) or two (a call: your
microphone to the other language into the virtual microphone, and the call's sound to your
language into your headphones). Create and change profiles with `lt config edit`, which opens
the config in `$EDITOR` and applies it when you close the editor:

```toml
[[profiles]]
name = "video"
[[profiles.directions]]
source = "video_in"
target = "ru"
key = "work"
```

```sh
lt config edit
lt profiles list
lt profiles show video
```

### Running

```sh
lt run video
lt run
lt run --from video_in --to ru --key trial
```

`lt run` without a name runs the last profile; `--from/--to/--key` runs one direction without
saving a profile. Transcripts print as `[12:03:41] A heard: ...` and `A said: ...`. Ctrl+C
stops and prints the time sent and received with an estimated cost. Exit codes: 0 done,
1 error, 2 invalid usage or no default profile, 3 a profile runs in another process.

The translation lags the speaker by a few seconds. For videos, delay the picture in the player
instead of the sound, for example with mpv:

```sh
mpv --audio-device=pulse/video_in --audio-delay=-2 <url>
```

### Cleanup

```sh
lt profiles rename video movies
lt profiles delete movies
lt keys remove trial
lt devices persist call_mic off
lt devices remove call_mic
lt devices reconcile
```

`lt devices remove`, `lt keys remove` and `lt profiles delete` accept `--if-exists` to exit 0
when the named entry does not exist (refusals for in-use or unmanaged items still fail).
`lt devices reconcile` rewrites the persistence file from the config and lists endpoints an
earlier version left behind.

### Migrating from the prototype

The prototype in `prototype/` keeps working on its own; both can be installed side by side
(their devices and persistence files have different names). To switch:

1. Remove the prototype's devices with `uv run translate.py teardown` in `prototype/` (it
   deletes only its own devices and its own `live-translate.conf`).
2. Create devices with `lt devices add-sink` / `lt devices add-mic` and point your apps at
   them.
3. Keep `GEMINI_API_KEY` / `GEMINI_API_KEY_FREE` (the default keys read them) or store the
   values with `lt keys add`.

## Tray app

`live-translate` is the desktop frontend: a tray icon to start, switch and stop profiles, and a
settings window with the same profiles, devices, providers and keys as `lt`. Both use the same
config, and only one translation runs at a time per user, whichever started it.

```sh
cargo build -p lt-ui-slint --release
install -Dm755 target/release/live-translate ~/.local/bin/live-translate
~/.local/bin/live-translate --install-desktop
```

`--install-desktop` writes `live-translate.desktop` and the icons under
`$XDG_DATA_HOME` (`~/.local/share`) and exits; the app then appears in the GNOME app grid.
Run it again after moving the binary. "Launch at login" on the General page writes
`~/.config/autostart/live-translate.desktop`.

GNOME shows tray icons only with the [AppIndicator and KStatusNotifierItem
Support](https://extensions.gnome.org/extension/615/appindicator-support/) extension
(`gnome-shell-extension-appindicator` on Fedora), enabled before the app starts. KDE and most
other desktops need nothing extra.

- With a tray, closing the window hides it; translation keeps running until Stop or Quit in
  the tray menu.
- Without a tray (no extension, or it was turned off) the app is window-only: the window says
  so, and closing it quits the app. If the tray goes away while the window is hidden, the
  window is shown.
- One instance per user: launching it again shows the running instance's window and exits.
- Quit stops the translation and exits within 3 s; the final usage and cost of each run go to
  `~/.local/state/live-translate/live-translate.log`. The window size and last page are kept in
  `~/.local/state/live-translate/ui-state.toml`.

## Development setup

Fedora:

```sh
sudo dnf install rust cargo clippy rustfmt pipewire-devel clang-devel gcc-c++ fontconfig-devel
cargo build --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`clang-devel` is needed by bindgen (PipeWire and Signalsmith Stretch bindings), a C++14
compiler by Signalsmith Stretch, `fontconfig-devel` by the Slint window of `lt-ui-slint`
(it renders with OpenGL through Mesa, or in software without a GPU).

### End-to-end tests

The end-to-end suite runs the real `lt` binary against a private audio server and a fake
Gemini Live server on loopback. It needs these tools (a missing one fails the suite, it is
never skipped): `pipewire`, `wireplumber`, `pipewire-pulse`, `pactl`, `pw-dump`, `pw-play`
(pipewire, wireplumber, pipewire-pulseaudio, pipewire-utils, pulseaudio-utils), `dbus-daemon`,
`dbus-send` (dbus), `gnome-keyring-daemon` (gnome-keyring), `unshare`, `setpriv`
(util-linux) and `ip` (iproute), plus user namespaces enabled in the kernel.

```sh
scripts/e2e                  # the whole suite
scripts/e2e runs::           # tests whose name contains `runs::`
scripts/e2e --exact runs::video_run_translates_a_tone_into_the_output
scripts/e2e --self-test      # kills a victim run from outside, checks its cleanup left nothing
```

`scripts/e2e` builds the `e2e` test target and `lt-e2e-probe`, then runs the tests in their
own network, PID and mount namespaces: only loopback exists, so no connection can leave the
machine, empty tmpfs mounts hide `/run` and `$HOME/{.config,.local,.cache}`, and every
process of the run dies with the test binary. Each test gets its own temp
root with `HOME`, XDG config, state, data and runtime directories, `TMPDIR` and a cleared
environment; its own PipeWire, WirePlumber (no hardware monitors) and pipewire-pulse with
config files written by the harness; for tests that store keys, its own session bus and
unlocked GNOME Keyring; and dummy key values only. Your audio server, devices, config, keys,
keyring and a running `lt` are never touched. The temp base is removed when the run ends.
Running the `e2e` target directly (`cargo test --test e2e -- --ignored`) fails every test
with a pointer to `scripts/e2e`; plain `cargo test --workspace` skips them.

The harness is the dev-only crate `lt-e2e` (see its crate docs); the tests are in
`crates/lt-cli/tests/e2e`, one module per area, with one example test per kind in `fresh`,
`repeat`, `runs` and `stops`.

## Crate map

| Crate          | Role                                                                     |
| -------------- | ------------------------------------------------------------------------ |
| `lt-core`      | Pure domain: config model and validation, gate, pacing policy, cost, API types, port traits, opaque `Credential` |
| `lt-dsp`       | Time-stretch and the paced speech output (`SpeechOutput` port)            |
| `lt-gemini`    | `gemini-live` provider kind: Live WebSocket client, REST voices          |
| `lt-platform`  | Audio and virtual device backends (Linux: PipeWire; other OS: stub)      |
| `lt-secrets`   | `SecretStore`: OS keyring with environment-variable fallback             |
| `lt-engine`    | Engine actor: runs directions, config store, run lease, command/event API |
| `lt-bootstrap` | Composition root: builds concrete backends, registers provider kinds     |
| `lt-cli`       | `lt` command-line frontend                                               |
| `lt-ui-slint`  | `live-translate` tray app and settings window (Slint)                    |
| `lt-testkit`   | Fake adapters for tests (dev-dependency only)                            |
| `lt-e2e`       | End-to-end harness: sandbox, private audio server and keyring, fake provider, audio checks (dev-dependency only) |

## Layering rule

- `lt-core` depends on no other crate of ours and on no I/O crates.
- `lt-dsp`, `lt-gemini`, `lt-platform`, `lt-secrets` and `lt-engine` depend on `lt-core` only.
- `lt-bootstrap` depends on all adapters and the engine.
- Frontends (`lt-cli`, `lt-ui-slint`) depend on `lt-engine` and `lt-bootstrap` only.

The rule is enforced by `crates/lt-bootstrap/tests/dependency_rule.rs`.
`lt-e2e` may only be a dev-dependency. `unsafe` code is denied everywhere except
`lt-platform`, `lt-dsp` and the `pre_exec` hook of `lt-e2e`'s process supervision.

## Checking a real key

Automated tests only talk to fake servers on loopback. To check the Gemini provider against
the real service with a free-tier key (no audio is sent, so nothing is billed):

```sh
GEMINI_API_KEY_FREE=... cargo test -p lt-gemini --test real_key -- --ignored
```

It verifies the key with a Live session setup (target `en`, no voice) and lists the preset
voices for `ru`.
