## 1. Implementation

- [x] 1.1 `lt-core`: `DeviceStatus.clients: Vec<String>`; the stub platform keeps failing `observe` as unsupported, like its other methods.
- [x] 1.2 `lt-platform` (Linux): from the `pw-dump` already read for the device list, collect stream nodes (`Stream/Output/Audio` linked into a managed sink, `Stream/Input/Audio` linked from a managed source), engine capture and playback streams get property `live-translate.stream = true` (any process); skip nodes carrying it or `live-translate.managed`, name by `application.name`, else `application.process.binary`, else `node.name`; dedupe and sort. Unit tests on recorded `pw-dump` JSON: messenger on both devices, two players on one speaker, own capture and loopback skipped, nameless stream.
- [x] 1.2a e2e: with a run active in one `lt` process, `lt devices list` in another lists no client for the run's speaker.
- [x] 1.2b `DeviceList.default_sink` from the same `observe` graph dump as the device list (none when unknown; a failed default lookup does not fail the list). Test with the fake backend.
- [x] 1.3 `lt-engine`: device status carries clients. Test with the fake device backend.
- [x] 1.4 `lt-cli`: `clients:` in `lt devices list`, default output marked. Test.

## 2. End-to-end

- [x] 2.1 e2e: a `pw-play` stream into a managed speaker in the private server is listed as a client; a running translation of that speaker is not.

## 3. Checks

- [x] 3.1 fmt, clippy `-D warnings`, unit tests, `scripts/e2e`, `openspec validate add-device-clients --strict`.
- [ ] 3.2 Manual: Zoom/Telegram and a browser on the LT devices show their names.
