# Design

## Context

The ports in `lt-core/src/ports.rs` already separate the platform; `lt-platform/src/stub.rs` stands in for everything except Linux. `keyring` 4.2 already brings the Apple store. The only Mac for tests is one of 2013 with macOS 12 (Intel); the build for Apple Silicon is only checked by the compiler.

## Goals / Non-Goals

Goals: `lt run` on macOS translates from one device into another with the same engine; one adapter for macOS 12 and for 14.2+.

Non-goals: the App Store, a sandbox, a universal binary, automated audio tests on macOS.

## Decisions

### Names of devices

Core Audio identifies a device by its UID, which survives a reconnect and a reboot. One UID may have both an input and an output (a USB headset), while the engine looks endpoints up by name only and would take a headset used for both as a feedback loop. So the name has a prefix: `out:<UID>` is a sink, `in:<UID>` a source. Characters that validation refuses in names (whitespace, quotes, backslash) are percent-encoded. The description is the name shown by the system.

A loopback driver (transport type virtual, with input and output) is listed once, as the sink `out:<UID>`. Capturing this sink reads its input side, as capturing a sink on Linux reads its monitor. The existing feedback check then finds a loop through it without a new rule. Capturing any other `out:` is refused with a message that a loopback driver is needed. One function decides the kind of a device, for the list and for the streams.

### Streams

An IOProc on the device itself, without AudioUnit: the device must be exact and must not follow the default by itself. The IOProc only copies and converts between the device and an `rtrb` ring or `BlockSource`, with no lock and no allocation; the queue behind it is `capture.rs`. `Default` playback listens to the change of the default output and reopens, with `avoid` checked as on Linux: a default output that the run captures gives silence and `Unavailable` until the default changes. A device that disappears gives `Unavailable`; the stream reopens when the UID returns.

### Conversion

Core Audio gives the float format of the device, at 44.1, 48 or more kHz, interleaved or one buffer per channel. `convert.rs` is plain Rust without Core Audio and is tested on Linux: capture averages the first two channels (a mono device has one) and goes to 16 kHz `i16`; playback goes from the 24 kHz of the source to the rate of the device and writes the first two channels, the others stay silent. Only two channels count, because an average of all 16 of BlackHole 16ch would make a stereo sound eight times quieter. The resampler keeps its state between callbacks and is a small FIR of our own: `rubato` works in blocks of its own size, while the size of a callback varies, so it would need more buffers around it.

### Microphone permission

Reading any input, a loopback driver included, needs the microphone permission, and without it macOS gives silence. `AVCaptureDevice` reports the state, so capture asks for it before the first stream when undetermined, and fails with a clear message when denied, before anything is sent to the provider. On macOS 12 the place is System Preferences, Security & Privacy, Privacy, Microphone; from 13 on it is System Settings, Privacy & Security, Microphone. In a terminal the permission belongs to the terminal application.

### Host services

`host.rs` works as it is. Locations on macOS: config, state and the runtime directory with the lock files in `~/Library/Application Support`, which the system does not clean, unlike its temporary directories. `XDG_*` still wins when set, so tests and sandboxes work the same. The language comes from `CFLocaleCopyPreferredLanguages` when the environment names none.

### Window and tray

The tray is the one of Slint from `add-platform-groundwork`. A notification has one action: several become a menu on macOS. Launch at login is a LaunchAgent in `~/Library/LaunchAgents`; it takes effect at the next login. Opening the running app again from Finder starts no second process: the system sends the first one a "reopen" event, which winit does not pass on, so the app handles it itself and shows the window. A second process, started from a terminal, shows it through the socket as on Linux. The bundle is made by a script: binary, icon, `Info.plist` with `NSMicrophoneUsageDescription`. An ad-hoc signature is enough on the user's own Mac.

## Risks

- Headphones in the jack and the speakers may be one device for macOS, as they are one sink on Linux: after unplugging them the translation goes on through the speakers. To be seen on the Mac of 2013.
- macOS may ask for permission again after each rebuild, because an ad-hoc signature changes: known, development only.
- The renderer needs OpenGL, which on a Mac of 2013 is old: the software renderer is built in and can be chosen.
