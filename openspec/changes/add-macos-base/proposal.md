# Proposal

## Why

The app runs only on Linux: on macOS every audio, device and host operation is a stub. Both ways to get sound on macOS, a loopback driver such as BlackHole and the capture of an application on macOS 14.2+ (`add-macos-app-sound`), need the same base first: the build, host services, and playing into and capturing from Core Audio devices.

## What Changes

- The workspace builds and its tests pass on macOS 12 and later, on Intel and Apple Silicon.
- Core Audio adapter: list of devices, capture, playback, following the default output.
- Run lease, locks, config paths and system language on macOS.
- The window, the tray icon and launch at login on macOS, in an app bundle.
- Version 0.6.0.

A loopback driver installed by the user works as any other device: it can be the input of a direction or its output. Nothing in the code knows about a particular driver.

Not in this change: creating virtual devices, the original under the translation, `lt setup` and the wizard on macOS, signing, an installer.

## Capabilities

### New Capabilities
- `macos-platform`: devices, streams, host services and the app on macOS.

The behavior without virtual devices is that of `add-platform-groundwork`, which comes first.

## Impact

- `lt-platform`: new modules `macos` and `convert`. No config format change.
- `lt-bootstrap`: locations and system language. `lt-ui-slint`: launch at login, bundle.
- New dependencies, only on macOS: `objc2-core-audio` and the `objc2` crates it needs. The rate is converted by a small FIR filter of our own.
- Linux behavior does not change.
