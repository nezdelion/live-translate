# Design

## Decisions

### Build

`lt-e2e` drives a private PipeWire inside Linux namespaces. Its dependencies, library and tests are for Linux only; elsewhere its probe is an empty program and the tests `e2e` and `real_smoke` of `lt-cli` are empty. Every other test runs on every system; expectations that belong to one system (sockets, `.desktop` files, a missing `XDG_RUNTIME_DIR`) are marked for it.

A target without an adapter yet still builds with `stub.rs`.

### Host services

`linux/host.rs` becomes `host.rs`: `File::try_lock`, the lease, the lock and the atomic write are already portable. Private modes of files and folders and the sync of a directory are small functions per system; the rename is repeated briefly on Windows, where it fails while another process reads the file. The tests run everywhere.

### Capture

`CaptureQueue`, `pump` and the ring move from `linux/audio.rs` to `capture.rs`: 16 kHz mono samples in, timestamped chunks out, with loss and discontinuity as today. A capture stream of any system is this plus a guard that closes the source.

### Conversion

PipeWire and WASAPI convert the format themselves; Core Audio does not. So the conversion belongs to `add-macos-base`.

### Features

`DeviceBackend::features()` returns `Features { virtual_devices, apps }`, on Linux `true, false`. The engine passes it on. Without `virtual_devices`:

- `create` and everything that maintains virtual devices refuses or does nothing: `restore_passthrough` succeeds at once, so the start shows no error;
- `needs_setup` is false for the guided setup: `lt run` does not start it, `lt setup` refuses, and hints name `lt keys add`, `lt devices list`, `lt profiles add` and `lt profiles add-direction`;
- the window has no wizard and no "add translation" that creates devices; an empty window shows these commands.

### Input of a row

A row finds its input by name in the whole list of endpoints. Whether it is a microphone is a separate question, asked only for the choice of the microphone.

### Tray

`ksni` stays on Linux. The other systems use `SystemTrayIcon` of Slint (feature `system-tray`), which must live on the UI thread, while `Tray` is `Send + Sync` and is used from another one: the implementation is a proxy that posts the state through the event loop. Icons, states, texts and events are the same. It is compiled on Linux in tests only as far as the feature allows; it is not used there.

### Paths and commands of a system

`Locations` and the launch at login get their folders from one place per system. The launch at login takes its folder or registry key as a parameter, so that a test never touches the real one. The editor without `VISUAL` and `EDITOR` is `vi`, on Windows `notepad.exe`.
