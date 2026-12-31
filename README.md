<div align="center">

<img src="crates/lt-ui-slint/icons/live-translate.svg" width="96" alt="">

# Live Translate

**Hear any video or call in your language, and be heard in theirs.**

![Rust](https://img.shields.io/badge/Rust-2024-b7410e)
![Linux](https://img.shields.io/badge/Linux-PipeWire-2f6fde)
![macOS](https://img.shields.io/badge/macOS-12%2B_early-8a94a6)
![Windows](https://img.shields.io/badge/Windows-10%2B_early-8a94a6)

<img src="assets/window.png" width="700" alt="The main window: translations of a call both ways and of a TV; on the right the options of the first one are open">

</div>

Live Translate takes the sound of an app or your microphone, translates the speech with Gemini
Live Translate and speaks it into your headphones or into a virtual microphone for the call.

<p align="center">
<img src="assets/sound.svg" width="760" alt="The sound of the player or messenger goes through LT · App sound and Live Translate to your headphones; your microphone goes through Live Translate and LT · Translated mic to the messenger">
</p>

- **Several translations at once.** Both sides of a call and a video on the TV, each with its own
  language and switch.
- **The original stays.** On Linux it plays quietly under the translation and comes back at full
  volume when the translation stops or fails.
- **Pauses are not sent.** Audio goes to the service only while there is sound, and the session
  closes after a long pause.
- **Keeps up with fast video.** Speech plays at 0.5x to 3x without a change of pitch.
- **Keys stay safe.** They are kept in the secret store of the system, never in a config file.

There are two programs over one engine and one set of settings: `live-translate`, an app with a
window and a tray icon, and `lt`, a command line for scripts and fine tuning.

| System | State |
| --- | --- |
| Linux with PipeWire | Everything: virtual devices, guided setup, volume of the original |
| [macOS 12 or later](#macos) | Early: needs a loopback driver and a setup by commands |
| [Windows 10 and 11](#windows) | Early: translates an output or a microphone, setup by commands |

**Contents:** [The app](#the-app) · [macOS](#macos) · [Windows](#windows) ·
[Usage of `lt`](#usage-of-lt) · [Development](#development-setup) · [Crates](#crate-map)

## The app

Install it (see [Development setup](#development-setup) for the packages a build needs):

```sh
cargo install --locked --path crates/lt-ui-slint
live-translate --install-desktop
```

The second command adds Live Translate to the application menu, with its icon. Run it again if
you move the program.

Open Live Translate from the menu. The first start asks a few questions:

1. **Key.** Google Gemini translates the speech and needs a key. **Get key** opens the page
   where you create one; paste it into the field and press **Save and check**.
2. **Languages.** The language you want to hear and, if others should hear you translated,
   their language and your microphone.
3. **Output.** Your speakers or headphones. Use headphones in calls, otherwise the microphone
   picks up the translation.

The last step tells what to choose in your player or messenger: `LT · App sound` as the
speaker and, for your own speech, `LT · Translated mic` as the microphone. Then press
**Start translation**.

The main window has a row for every translation: what is translated and where it plays; the
dot before its name says whether it works. Press the name of a row for its device, key and the
original sound under the translation. **Add translation** adds another app, for example a TV,
without stopping a call. **How to connect apps** repeats what to choose where. The button at
the top right opens the settings: keys, profiles (sets of translations) and what happens at
login.

Closing the window leaves the app and a running translation in the tray; quit from the menu of
the icon. On a desktop without a tray, such as GNOME without an extension for it, closing the
window quits the app. The window is in Russian or English, after the locale of the system.

## macOS

macOS 12 or later. Live Translate cannot create virtual devices there: to translate the sound of
other programs, install a loopback driver, which is an output and an input at once. For example
[BlackHole](https://github.com/ExistentialAudio/BlackHole):

```sh
brew install blackhole-2ch
```

Restart the Mac after installing it.

Build the app. This needs Rust and the command line tools of Xcode (`xcode-select --install`):

```sh
scripts/macos-bundle
cargo install --locked --path crates/lt-cli
```

The script prints where the app is; drag it to Applications in Finder, which also replaces an
older one.

It has an icon in the menu bar and none in the Dock. Closing the window leaves it running; quit
from the menu of the icon.

There is no guided setup on macOS, so make the first profile with commands. `lt devices list`
shows the names: `out:...` is an output, `in:...` a microphone, and a loopback driver is listed
once, as an output. Put yours in place of `HEADPHONES` and the like, and keep the quotes.

```sh
lt keys add work --tier paid
lt devices list
lt config language en
lt profiles add main
lt profiles add-direction main video --input out:BlackHole2ch_UID --output "out:HEADPHONES" --key work
lt run main
```

Then choose BlackHole as the output in the player or messenger, or in the sound settings of the
system. Without `--output` the translation plays into the output of the system, except while that
is a source of the translation.

**Hearing the original.** What plays into BlackHole is silent for you. To hear it too, open Audio
MIDI Setup, create a Multi-Output Device with your headphones and BlackHole, and choose it in the
player. Name the headphones themselves in `--output`: the translation is not played into a
combined device that contains its own source.

**Your own speech in calls.** This needs a second loopback driver, such as `blackhole-16ch`:

```sh
lt profiles add-direction main me --input "in:MICROPHONE" --output out:BlackHole16ch_UID --language de --key work
```

Choose the second driver as the microphone in the messenger.

**Microphone permission.** macOS asks for it at the first start of a translation, and it is
needed for BlackHole too. If you refused, allow it in System Preferences, Security & Privacy,
Privacy, Microphone (from macOS 13: System Settings, Privacy & Security, Microphone). For `lt` the
permission belongs to the terminal it runs in.

Settings are in `~/Library/Application Support/live-translate` and key values in the Keychain.

Known limitations:

- No virtual devices of its own, and no control over the volume of the original.
- After a new build macOS may ask for the microphone and the Keychain again, because the app is
  signed only for this Mac.
- **Launch at login** remembers where the app is: turn it off and on after moving the app.
- Cmd+Q ends the app at once, without the total of the run in the log.
- Apple Silicon is checked by the compiler only.

## Windows

Windows 10 (1809 or later) and 11, x86_64. The window, the tray icon, launch at login and
nearly all commands of `lt` are the same; virtual devices, the volume of the original and the
guided setup are not there yet. The input of a translation is a microphone or an output of
Windows: whatever plays on that output is translated.

Install both programs; Windows may warn about them at the first start, because they are not
signed:

```sh
cargo install --locked --path crates/lt-ui-slint
cargo install --locked --path crates/lt-cli
```

The first profile is made by commands. This one translates what plays on the speakers into the
headphones; `lt devices list` shows the names to use, which have braces and need quotes:

```sh
lt keys add work --tier paid
lt devices list
lt profiles add main
lt profiles add-direction main listen --input "{0.0.0.00000000}.{speakers}" --language en --key work --output "{0.0.0.00000000}.{headphones}"
lt run main
```

After that the profile also starts from the window of `live-translate`.

To translate only one app, or to be heard translated in a call, install a virtual cable, for
example [VB-CABLE](https://vb-audio.com/Cable/). Windows lists its two ends as two devices;
what plays into `CABLE Input` is recorded from `CABLE Output`:

- **One app.** Choose `CABLE Input` as the output of the app (Settings > System > Sound >
  Volume mixer) and use it as `--input`.
- **Your own speech.** Add a direction with your microphone as `--input` and `CABLE Input` as
  `--output`, and choose `CABLE Output` as the microphone in the messenger. One cable carries
  one of the two; both at once need two cables.

Known limits:

- The input and the output of a direction must be different devices. A loop through a cable,
  whose ends are two devices, is not recognized.
- With a cable you do not hear the original.
- If the microphone gives an error, allow it to desktop apps in Settings > Privacy & security >
  Microphone.
- Windows decides whether a second launch may bring the window to the front; otherwise its
  button in the taskbar flashes.

The config is in `%APPDATA%\live-translate`, the key bindings and the app log in
`%LOCALAPPDATA%\live-translate`, the key values in the Credential Manager. `lt config edit`
opens Notepad unless `EDITOR` is set.

## Usage of `lt`

```sh
cargo install --locked --path crates/lt-cli
lt setup
```

`lt setup` asks for your Gemini API key (or reuses a working one), your language, and optionally
whether to translate your own speech, creates persistent virtual devices (`LT · App sound`
and, if needed, `LT · Translated mic`) with passthrough and profile `main`, shows what to
pick in your player or messenger, and offers to start. Running `lt run` in a terminal before
anything is configured opens the same setup. Run `lt setup` again whenever you change
headphones, microphone or language.

`lt` keeps its config in `~/.config/live-translate/config.toml` and key bindings in
`~/.local/state/live-translate/keys.toml`. Key values never go to either file: they are kept
in the system secret store (GNOME Keyring, KWallet) or read from an environment variable.
`lt --help` and `lt <command> --help` list every option.

The sections below are for fine tuning devices, keys, profiles and options directly.

### Devices

A virtual speaker is an output that applications (a video player, a call app) play into; the
translator listens to it. A virtual microphone is an input that call apps record from; the
translator speaks into it.

```sh
lt devices add-speaker video_in --description Video-In --persist
lt devices add-mic call_mic --description Translated-Mic
lt devices passthrough video_in alsa_output.usb-headset --volume 15
lt devices passthrough call_mic alsa_input.usb-mic
lt devices list
```

`--persist` recreates the device when the audio server restarts (it writes
`~/.config/pipewire/pipewire-pulse.conf.d/live-translate-devices.conf`); without it the device
lives until the next restart and is recreated when a profile starts. `lt devices passthrough` routes a device's original audio through the audio server to a named sink
(for a speaker) or from a named source (for a mic), waiting if the target endpoint is currently
absent. It runs at `--volume <percent>` (default 15% for a speaker, 0% for a mic) while
translating, and returns to 100% when translation stops or is lost (after a crash, the last volume
remains until restored by the next `lt run`); pass `off` to disable it.
`lt devices list` shows current passthrough status and volume as well as the system's audio
endpoints, which are the names `--input` and `--output` accept.

### Providers and keys

```sh
lt providers list
lt providers show gemini
lt providers voices gemini ru
lt keys add work --tier paid
lt keys add trial --tier free --env GEMINI_API_KEY_FREE
lt keys list
lt keys check
lt keys check work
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

A profile holds any number of directions (for example a video in a foreign language, a
two-way call, or both at once). Each direction has a unique `id` within the profile and can
be switched on or off with `enabled` (default true). Create a profile and manage its
directions from the command line:

```sh
lt config language ru
lt profiles add video
lt profiles add-direction video tv --input video_in --key work
lt profiles set video tv --language de
lt profiles list
lt profiles show video
lt profiles disable video tv
lt profiles enable video tv
```

`lt config language <code>` sets your own language (`lt config language` prints it); new
listening directions (`add-direction` and ad-hoc `lt run`) use it when `--language` is
omitted, unless `--output` is a virtual microphone (which translates for the other side and
needs `--language`). Existing directions keep their stored language.

`lt profiles add-direction` takes `--input`, `--key`, optional `--language` and optional
`--output` (endpoint to play into, default: the system output). `lt profiles set` changes
any subset of those fields, and `lt profiles remove-direction <profile> <id>` removes one
direction.

Other direction options (`voice`, `playback_speed` 0.5-3 default 1, `echo_target_language`
default false, `source_language`, `silence_threshold_db` -90 to 0 default -50,
`close_after_silence_s` 10-110 default 90), resetting `output` to the system default and
reordering directions are edited with `lt config edit`, which opens the config in `$EDITOR`
and applies it when you close the editor:

```sh
lt config edit
```

### Running

```sh
lt run video
lt run
lt run --input video_in --language ru --key trial
```

`lt run` without a name runs the last profile, or the only one if there is just one;
`--input` and `--key` (with optional `--language`, `--output`, `--voice`, `--speed`,
`--echo`) run one direction without saving a profile (id `adhoc`). Transcripts print as `[12:03:41] tv heard: ...` and
`tv said: ...`. Ctrl+C stops and prints the time sent and received with an estimated cost.
Exit codes: 0 done, 1 error, 2 invalid usage or no default profile, 3 a profile runs in
another process.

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
2. Create devices with `lt devices add-speaker` / `lt devices add-mic` and point your apps at
   them.
3. Keep `GEMINI_API_KEY` / `GEMINI_API_KEY_FREE` (the default keys read them) or store the
   values with `lt keys add`.

## Development setup

Fedora:

```sh
sudo dnf install rust cargo clippy rustfmt pipewire-devel clang-devel gcc-c++
cargo build --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`clang-devel` is needed by bindgen (PipeWire and Signalsmith Stretch bindings), a C++14
compiler by Signalsmith Stretch.

For Windows build on Windows, or on Linux with `cargo-zigbuild`; `llvm-rc` then adds the icon and
the version to `live-translate.exe`:

```sh
RC_x86_64_pc_windows_gnu=llvm-rc cargo zigbuild --release --target x86_64-pc-windows-gnu -p lt-cli -p lt-ui-slint
```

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

One opt-in smoke checks protocol compatibility with the real service, outside
`scripts/e2e` (it needs the network) and only by exact name with `LT_E2E_REAL_SMOKE=yes`; the
key is read from the variable named by `LT_E2E_REAL_KEY_VAR` and passed only to `lt`. It
needs `espeak-ng`, which speaks a public-domain sentence into a private audio server:

```sh
cargo build -p lt-e2e --bin lt-e2e-probe
LT_E2E_REAL_SMOKE=yes LT_E2E_REAL_KEY_VAR=GEMINI_API_KEY_FREE LT_E2E_PROBE=$PWD/target/debug/lt-e2e-probe \
  cargo test -p lt-cli --test real_smoke -- --ignored --exact smoke --nocapture
```

The harness is the dev-only crate `lt-e2e` (see its crate docs); the tests are in
`crates/lt-cli/tests/e2e`, one module per area, with one example test per kind in `fresh`,
`repeat`, `runs` and `stops`.

## Crate map

| Crate          | Role                                                                     |
| -------------- | ------------------------------------------------------------------------ |
| `lt-core`      | Pure domain: config model and validation, gate, pacing policy, cost, API types, port traits, opaque `Credential` |
| `lt-dsp`       | Time-stretch and the paced speech output (`SpeechOutput` port)            |
| `lt-gemini`    | `gemini-live` provider kind: Live WebSocket client, REST voices          |
| `lt-platform`  | Audio and virtual device backends (Linux: PipeWire, macOS: Core Audio, Windows: WASAPI; other OS: stub) |
| `lt-secrets`   | `SecretStore`: OS keyring with environment-variable fallback             |
| `lt-engine`    | Engine actor: runs directions, config store, run lease, command/event API |
| `lt-bootstrap` | Composition root: builds concrete backends, registers provider kinds     |
| `lt-cli`       | `lt` command-line frontend                                               |
| `lt-ui-slint`  | `live-translate`: window and tray icon                                   |
| `lt-testkit`   | Fake adapters for tests (dev-dependency only)                            |
| `lt-e2e`       | End-to-end harness: sandbox, private audio server and keyring, fake provider, audio checks (dev-dependency only) |

## Layering rule

- `lt-core` depends on no other crate of ours and on no I/O crates.
- `lt-dsp`, `lt-gemini`, `lt-platform`, `lt-secrets` and `lt-engine` depend on `lt-core` only.
- `lt-bootstrap` depends on all adapters and the engine.
- Frontends (`lt-cli`, `lt-ui-slint`) depend on `lt-engine` and `lt-bootstrap` only.

The rule is enforced by `crates/lt-bootstrap/tests/dependency_rule.rs`.
`lt-e2e` may only be a dev-dependency. `unsafe` code is denied everywhere except
`lt-platform`, `lt-dsp`, the `pre_exec` hook of `lt-e2e`'s process supervision and the handler of
one macOS event in `lt-ui-slint`.

## Checking a real key

Automated tests only talk to fake servers on loopback. To check the Gemini provider against
the real service with a free-tier key (no audio is sent, so nothing is billed):

```sh
GEMINI_API_KEY_FREE=... cargo test -p lt-gemini --test real_key -- --ignored
```

It verifies the key with a Live session setup (target `en`, no voice) and lists the preset
voices for `ru`.
