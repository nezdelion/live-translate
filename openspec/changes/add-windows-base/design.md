# Design

## Goals / Non-Goals

Goals: `lt run` on Windows translates from one device into another with the same engine.

Non-goals: the Microsoft Store, exclusive mode, ASIO.

## Decisions

### Devices

The name of an endpoint is its WASAPI id, for example `{0.0.0.00000000}.{guid}`: inputs and outputs already have different ids, so no prefix is needed. The description is the name shown by Windows. Any output can be captured through loopback, as a sink on Linux through its monitor, so an output is valid as an input of a direction and the feedback check works unchanged. An output that plays nothing gives no packets in loopback; the adapter fills the gap with silence, because the engine counts time by sound. A loopback stream driven by events needs Windows 10 1703; the stated minimum is 1809.

The two ends of a virtual cable are two devices for the system. A loop through a cable is not recognized: a known limit.

### Streams

Shared mode, driven by events, on a thread with the `Pro Audio` class. Conversion of the format is left to WASAPI (`AUTOCONVERTPCM`). A lost device gives `Unavailable`, and the stream reopens when the id returns. `Default` playback follows `IMMNotificationClient` with `avoid` checked as on Linux; the automatic routing of WASAPI is not used, because it ignores `avoid`.

### Host services

The lease, the lock and durable writes are the shared `host.rs`. Different are: folders (`%APPDATA%` for the config, `%LOCALAPPDATA%` for state and locks, `XDG_*` wins when set), no file mode (the folders are private to the user already), no sync of a directory, and a rename that fails for a moment while another process reads the file: it is repeated briefly. The language comes from `GetUserPreferredUILanguages`.

### App

- Tray: the one of Slint from `add-platform-groundwork`.
- One instance: a named pipe instead of a socket file; the lock file stays.
- Launch at login: a value in `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
- `live-translate.exe` has no console, `lt.exe` has one.
- Key values are in the Credential Manager through `keyring`, which already brings it.

### Tests without Windows

The unit tests and `lt.exe` run under Wine on Linux: host services, folders, the pipe, the state machine. Wine is no proof for WASAPI, so streams, tray and login are checked on a real Windows.

## Risks

- `notify-rust` may not report a click on Windows. Then a notification only informs.
- Without a signature SmartScreen warns at the first start: expected until there is an installer.
