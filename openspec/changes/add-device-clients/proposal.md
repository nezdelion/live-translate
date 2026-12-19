# Proposal

## Why

The new main screen (`redesign-tray-ui`) shows under each row which application actually uses the row's virtual device ("connected: Zoom"), so the user sees at once that the messenger or the browser picked the wrong device, and warns when two applications play into one virtual speaker (their speech is mixed into one translation). The app chooses nothing for other applications; it can only observe the audio graph.

## What Changes

- Device status of a managed device lists its clients: application names of streams playing into a virtual speaker, or recording from a virtual microphone. Streams of this app in any process (engine capture and playback, passthrough loopbacks) are not clients; engine streams get a fixed marker property for this.
- The device list also names the system default output, so the setup wizard can preselect the user's headphones.
- `lt devices list` shows the clients and marks the default output.
- Read on request from the same graph dump as the device list; no events, no polling inside the engine. The UI asks while its window is visible.
- Not in this change: moving other applications' streams, per-tab browser detection, conflict rules in the engine (the UI shows a warning when a speaker has two or more clients).

## Capabilities

### Modified Capabilities
- `virtual-devices`: clients of managed devices.
- `cli`: clients in the device list.

## Impact

- `lt-core`: `DeviceStatus.clients: Vec<String>`, `DeviceList.default_sink: Option<String>`.
- `lt-platform` (Linux): parse stream nodes and links from `pw-dump` (already read for the device list); a client is the `application.name` (fallback `application.process.binary`, then node name) of a non-managed stream node linked to the managed endpoint.
- `lt-engine`: pass through in device status.
- `lt-cli`: column/line in `lt devices list`.
- `lt-e2e`: a test stream (pw-play / pw-record in the private server) appears as a client.
