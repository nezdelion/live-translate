# Proposal

## Why

macOS (`add-macos-base`) and Windows (`add-windows-base`) need the same preparation: the workspace does not build without PipeWire, host services and the capture queue are written for Linux only, and the window and the CLI assume that virtual devices can be created. Done once and first, it lets the two systems be added in parallel without the same code written twice.

## What Changes

- The workspace builds on every system; the end-to-end harness exists only on Linux.
- Host services, the capture queue and the conversion of a device format are shared; a system adds only what differs.
- The platform says which features it has. Where it has no virtual devices, nothing offers or requires them, and every way into the setup explains the setup by hand.
- The window recognizes any existing input of a direction, not only LT devices and microphones.
- A second tray, made of Slint's own, for the systems without `ksni`.

Behavior on Linux does not change, so the version does not change either: it grows with the first system that uses this.

## Capabilities

### Modified Capabilities
- `virtual-devices`: behavior on a platform that cannot create devices.

## Impact

`lt-core` (`Features`), `lt-platform`, `lt-engine`, `lt-cli`, `lt-e2e`, `lt-bootstrap`, `lt-ui-slint`. No config format change.
