## 1. Implementation

- [x] 1.1 `lt-platform`: `monitor.channel-volumes=false` on every virtual sink, live and in the persistence file. End-to-end test with a lowered and a muted sink, for a speaker and a microphone.
- [x] 1.2 Version 0.5.1.

## 2. Checks

- [x] 2.1 fmt, clippy `-D warnings`, unit and end-to-end tests, `openspec validate fix-virtual-sink-volume --strict`.
