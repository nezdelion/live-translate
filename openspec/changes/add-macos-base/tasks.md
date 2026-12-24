# Tasks

Needs `add-platform-groundwork`. Each group ends with fmt, clippy and unit tests green on Linux, `cargo check` for both Mac targets, and tests on the Mac with macOS 12.

## 1. Host

- [ ] 1.1 `lt-bootstrap`: locations, runtime directory and system language on macOS; tests with `XDG_*` set and unset
- [ ] 1.2 `cargo test --workspace` on the Mac; `lt keys` with the Keychain by hand

## 2. Core Audio

- [ ] 2.1 `macos/devices.rs`: list, names, default output, kind of a device; unit tests for names and kinds
- [ ] 2.2 `convert.rs`: 44.1, 48 and 96 kHz, both layouts of buffers, 1, 2 and 16 channels; tests of duration, level and no click between callbacks
- [ ] 2.3 Microphone permission, before the capture
- [ ] 2.4 `macos/audio.rs`: capture, playback, default output with `avoid`, lost and returned device; unit tests of the state machine without hardware
- [ ] 2.5 By hand on macOS 12 with BlackHole 2ch and 16ch: a video translated into headphones; own speech into a messenger; headphones unplugged; default output changed, also to BlackHole; permission asked, denied, given later

## 3. App

- [ ] 3.1 Launch at login with a LaunchAgent; one action in a notification
- [ ] 3.2 `scripts/macos-bundle`: the bundle with `Info.plist`, `LSMinimumSystemVersion` 12.0 and an ad-hoc signature
- [ ] 3.3 By hand on macOS 12: window, menu bar, notification, second launch, launch at login

## 4. Finish

- [ ] 4.1 README: macOS with a loopback driver; version 0.6.0
- [ ] 4.2 fmt, clippy `-D warnings`, unit and end-to-end tests on Linux, `openspec validate add-macos-base --strict`
