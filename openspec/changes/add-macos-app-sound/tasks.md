# Tasks

Needs `add-macos-base`. Each group ends with fmt, clippy and unit tests green on Linux and is reviewed before the next.

## 1. Probe on a Mac with macOS 14.2 or later

A small program outside the workspace. Results go to design.md; an assumption that fails changes the design before group 2.

- [ ] 1.1 Capture Chrome; silence it and mix it at 15% into the default output, then into Bluetooth headphones; listen for gaps for 10 minutes
- [ ] 1.2 Both taps at once: capture still has sound while the other tap silences
- [ ] 1.3 `kill -9` during the mix: Chrome is heard again, and how fast
- [ ] 1.4 Permission: not decided, denied, allowed, withdrawn while running; the check by tapping the own process; from a bundle and from Terminal
- [ ] 1.5 Processes of Chrome, Firefox, Safari, Zoom, Telegram and a player: bundle IDs, paths, when they appear and disappear

## 2. Core and engine

- [ ] 2.1 `DeviceKind::App`, `Device.app`, validation, feedback check; test every `profiles` scenario
- [ ] 2.2 `DeviceBackend::apps()`, `CaptureEvent::NotAllowed`, presence and status of application devices, control of the original; test the `app-sound` scenarios that need no real sound with the fake platform
- [ ] 2.3 Setup with an application; test every `engine-api` scenario
- [ ] 2.4 Linux refuses the new kind; existing end-to-end tests pass unchanged

## 3. macOS adapter

- [ ] 3.1 `macos/apps.rs`: list of applications, their processes and changes; unit tests for the matching with the data of 1.5
- [ ] 3.2 `macos/tap.rs`: capture, application that quits and returns
- [ ] 3.3 The original: silence and mix, target that disappears, exit
- [ ] 3.4 Check of the permission; `NSAudioCaptureUsageDescription` in the bundle; functions looked up at run time
- [ ] 3.5 Starts on macOS 12, where the direction fails with the reason

## 4. Interfaces

- [ ] 4.1 `lt setup`, `lt devices add-app`, `lt devices list`; test every `cli` scenario
- [ ] 4.2 Wizard and main window; texts in English and Russian; test every scenario with the fake platform; pictures

## 5. Finish

- [ ] 5.1 By hand on macOS 14.2 or later: empty config to a translated video; a call in Zoom, listening only; permission denied and allowed; the app killed
- [ ] 5.2 README: macOS, permission, known limits; version 0.7.0
- [ ] 5.3 fmt, clippy `-D warnings`, unit and end-to-end tests on Linux, `openspec validate add-macos-app-sound --strict`
