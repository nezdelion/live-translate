# Tasks

Needs `add-platform-groundwork`. Each group ends with fmt, clippy and unit tests green on Linux, `cargo check --workspace --all-targets` for Windows, and the unit tests under Wine.

## 1. Host

- [x] 1.1 `host.rs` on Windows: no modes, no sync of a directory, repeated rename
- [x] 1.2 `lt-bootstrap`: folders and system language; tests with `XDG_*` set and unset; process tests of `lt.exe` get temporary folders
- [x] 1.3 The editor: `notepad.exe` when none is set, a quoted path with spaces

## 2. WASAPI

- [x] 2.1 `windows/devices.rs`: list, default output, changes
- [x] 2.2 `windows/audio.rs`: capture, loopback with silence, playback, default output with `avoid`, lost and returned device; unit tests of the state machine without hardware
- [x] 2.3 Message for a microphone that is not allowed

## 3. App

- [x] 3.1 One instance through a named pipe, notifications, launch at login; tests of the pipe, and of the login with a temporary registry key
- [x] 3.2 Icon and version in the executable, no console

## 4. By hand on Windows

- [ ] 4.1 `cargo test --workspace`; `lt keys` with the Credential Manager
- [ ] 4.2 From speakers into headphones, with pauses in the sound; own speech into a messenger through a virtual cable; device unplugged; default output changed; microphone not allowed; mono speech in both ears; a buffer of 100 ms accepted for capture
- [ ] 4.3 Window, tray, second launch, launch at login

## 5. Finish

- [x] 5.1 README: Windows, first profile without the setup; version 0.8.0
- [x] 5.2 fmt, clippy `-D warnings`, unit and end-to-end tests on Linux, `openspec validate add-windows-base --strict`
