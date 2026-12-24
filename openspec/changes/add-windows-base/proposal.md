# Proposal

## Why

On Windows every audio, device and host operation is a stub. Capturing an application (`add-windows-app-sound`) needs the same base as on macOS: the build, host services, and streams on real devices.

## What Changes

- The workspace builds and its tests pass on Windows 10 (1809 or later) and 11, x86_64.
- WASAPI adapter: list of devices, capture of inputs and outputs, playback, following the default output.
- Run lease, locks, durable writes, folders and system language on Windows.
- The window, the tray icon, notifications, one instance and launch at login.
- Version: the next minor one.

A virtual cable installed by the user (for example VB-CABLE) works as any other device.

Not in this change: creating virtual devices, the original under the translation, `lt setup` and the wizard on Windows, ARM64, an installer, signing.

## Capabilities

### New Capabilities
- `windows-platform`: devices, streams, host services and the app on Windows.

The behavior without virtual devices is that of `add-platform-groundwork`, which comes first.

## Impact

- `lt-platform`: new module `windows`. `lt-bootstrap`: folders and language. `lt-ui-slint`: instance, notifications, launch at login.
- New dependencies, only on Windows: `wasapi` and `windows`.
- Linux behavior does not change.
