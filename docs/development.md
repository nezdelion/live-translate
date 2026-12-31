# Development

## Build

Fedora:

```sh
sudo dnf install rust cargo clippy rustfmt pipewire-devel clang-devel gcc-c++
cargo build --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Install both programs from the source:

```sh
cargo install --locked --path crates/lt-ui-slint
cargo install --locked --path crates/lt-cli
```

`clang-devel` is needed by bindgen (PipeWire and Signalsmith Stretch bindings), a C++14
compiler by Signalsmith Stretch.

For Windows build on Windows, or on Linux with `cargo-zigbuild`; `llvm-rc` then adds the icon and
the version to `live-translate.exe`:

```sh
RC_x86_64_pc_windows_gnu=llvm-rc cargo zigbuild --release --target x86_64-pc-windows-gnu -p lt-cli -p lt-ui-slint
```

## End-to-end tests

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

On macOS, `scripts/macos-bundle` builds the app and prints where it is. It needs Rust and the
command line tools of Xcode (`xcode-select --install`).

## Release

A pushed tag `v*` runs `.github/workflows/release.yml`: it tests and builds on every system and
makes a draft release, to be checked and published by hand. The build for Linux runs in a
container and can be tried without GitHub:

```sh
podman run --rm -v "$PWD:/src:Z" docker.io/library/debian:12 /src/scripts/ci-linux
```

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
