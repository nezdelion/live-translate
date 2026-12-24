# Proposal

## Why

Windows, like macOS 14.2, gives the sound of a chosen application without a driver. With the device kind `app` of `add-macos-app-sound` the user picks the application, and nothing changes in the player. Without this they would need a virtual cable.

## What Changes

- The Windows adapter for application devices: list, capture, quiet original.
- The original stays on the output of the application; the app only turns down its volume in the Windows mixer and puts it back.
- A watcher process puts the volume back when the app is killed.
- Version: the next minor one.

Not in this change: a virtual microphone, an installer, applications whose sound Windows does not let others capture.

## Capabilities

### Modified Capabilities
- `app-sound`: where the original plays, by platform; the volume of the application after exit; which Windows is needed.

## Impact

- Needs `add-windows-base` and the parts of `add-macos-app-sound` that do not depend on the system: groups 2 (core and engine) and 4 (interfaces). If Windows goes first, these two groups are done with it.
- `lt-platform`: `windows/apps.rs`, `windows/capture.rs`, `windows/volume.rs`. The engine and the interfaces get no code for Windows.
- Checking needs Windows 11. A probe comes first.
