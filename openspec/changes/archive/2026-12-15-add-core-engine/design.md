# Design

## Context

- Behavioral reference: `prototype/translate.py` + `prototype/player.py` (git-ignored, local only). Its constants are the spec defaults: 16 kHz in / 24 kHz out, 100 ms chunks, 5 s input queue, 300 ms pre-roll, 1 s hangover, -50 dBFS gate, 90 s idle close, catch-up factor `1 + 0.5 * (backlog - 1)`.
- Lessons from the prototype: `pw-play` exits when input runs dry (output must be continuous); the service closes after 120 s without client audio; auth errors must not loop; reported-latency tricks on null sinks do not propagate to players.
- Provider documentation saved in `docs/reference/gemini-live-translate.md` (Live Translate guide incl. the supported-language table).
- Live API wire format (google-genai 3.9 SDK converters, Gemini Developer API):
  - URL `wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent`, key in `x-goog-api-key` header.
  - First client message:
    ```json
    {"setup": {
      "model": "models/gemini-4-live-translate",
      "generationConfig": {
        "responseModalities": ["AUDIO"],
        "translationConfig": {"targetLanguageCode": "ru", "echoTargetLanguage": false},
        "speechConfig": {"voiceConfig": {"prebuiltVoiceConfig": {"voiceName": "Kore"}}}
      },
      "inputAudioTranscription": {},
      "outputAudioTranscription": {}
    }}
    ```
    `speechConfig` is omitted entirely when no voice is set. Model ids are normalized to exactly one `models/` prefix.
  - Client sends `{"realtimeInput": {"audio": {"data": "<base64>", "mimeType": "audio/pcm;rate=16000"}}}` and `{"realtimeInput": {"audioStreamEnd": true}}`.
  - Server messages (text or binary frames, UTF-8 JSON, several top-level fields possible): `setupComplete`, `serverContent{modelTurn.parts[].inlineData{mimeType,data}, inputTranscription.text, outputTranscription.text, turnComplete, generationComplete, interrupted}`, `goAway{timeLeft: "<n>s"}`, `usageMetadata`. Errors arrive as WS close codes/reasons (for example 1007 "API key not valid", 1008 policy/inactivity, 1011 internal).
  - Voices: `GET {rest}/v1beta/voices?type=prebuilt&page_token=...` (response `next_page_token`, same filters on every page), languages: fixed table from the docs.
- Host: Fedora 44, PipeWire 1.6 with pipewire-pulse and WirePlumber, GNOME. Rust 1.100 from Fedora packages (no rustup, no cross targets). Build deps installed: `pipewire-devel`, `clang-devel`, C++ compiler.

## Goals / Non-Goals

**Goals:**
- Layering where the GUI, the platform backend and the translation provider can each be replaced without touching the others.
- Pure, unit-testable core (gate, pacing policy, cost, config validation) with no I/O.
- Linux/PipeWire backend at feature parity with the prototype.

**Non-Goals:**
- GUI and tray (next change: `add-slint-tray-ui`).
- Windows/macOS audio backends and CI for them. Non-Linux targets get a build-only stub whose every audio and device operation returns `Unsupported`; it is compile-checked on Linux only (no cross targets installed). Real Windows/macOS backends, which will support audio without device creation, are later changes.
- Subtitle overlay, local VAD model, provider kinds other than `gemini-live` (the extension point is built and tested with fake kinds), Vertex AI auth (OAuth / service accounts).
- A shared daemon: CLI and tray each run an engine; one active run per user is enforced by a lease.

## Decisions

### Crate layout and composition root

```
crates/
  lt-core       pure domain: config model + validation, gate state machine, pacing speed
                policy, cost, API types (commands/events/status, serde), port traits,
                opaque `Credential`. No tokio I/O, no platform deps.
  lt-dsp        time-stretch + paced renderer; implements the core `SpeechOutput` port
                on top of a platform playback stream given to it.
  lt-gemini     `gemini-live` provider kind: Live WebSocket client, REST voices.
  lt-platform   `AudioBackend` + `DeviceBackend` impls; cfg-selected modules:
                linux/ (PipeWire), stub/ (build-only, everything Unsupported).
  lt-secrets    `SecretStore` impl: OS keyring + env fallback.
  lt-engine     orchestrator actor: runs directions, config store, run lease, API.
  lt-bootstrap  composition root: builds concrete backends, registers provider kinds,
                installs the TLS crypto provider, returns `EngineHandle`.
  lt-cli        library `lt_cli::run(args, handle, io)` + thin `main` (binary `lt`).
  (next) lt-ui-slint  binary `live-translate`.
```

Dependency rule (checked by a test that runs `cargo metadata`):
- `lt-core` depends on no other crate of ours and on no I/O crates.
- `lt-engine` depends on `lt-core` only (of ours).
- `lt-dsp`, `lt-gemini`, `lt-platform`, `lt-secrets` depend on `lt-core` only.
- `lt-bootstrap` depends on all adapters + engine. Frontends (`lt-cli`, later UI) depend on `lt-engine` (API types, `EngineHandle`) and `lt-bootstrap` only.
- `lt-testkit` (fakes shared by engine and CLI tests, including the real Linux host on a temp dir) depends on `lt-core` and `lt-platform` and is only ever a dev-dependency.

Ports in `lt-core` (sketch, async where I/O):
- `AudioBackend { open_capture(endpoint) -> CaptureStream; open_playback(endpoint, rate, source: Box<dyn BlockSource>) -> PlaybackStream }` - capture yields timestamped 100 ms chunks plus availability events; `BlockSource` (core trait) is pulled by the platform for pre-rendered blocks (`fill(&mut [i16]) -> generation`), `PlaybackStream` exposes availability events and `deactivate()` (disconnect without draining).
- `HostServices { run_lease(), state_lock(), atomic_write(path, bytes) -> Committed | NotCommitted | Uncertain }` - lease, coordination lock and durable writes are platform services (Linux: flock + rename + fsync), so the engine has no OS-specific code.
- `SpeechOutputFactory { open(endpoint, base_speed) -> Box<dyn SpeechOutput> }`, `SpeechOutput { push(pcm, turn_id); end_turn(turn_id); cancel_turn(turn_id); backlog(); deactivate() }` (`deactivate` drops all unplayed audio at once and disconnects) - implemented in `lt-dsp` over an `AudioBackend` playback stream; wired in bootstrap. The engine sees only these traits.
- `DeviceBackend { list, create(&Device), remove, write_persistence }` - `create` builds every endpoint of the device (`Device.kind` selects sink or microphone pair) and leaves nothing behind on failure.
- `ProviderKind { id, capabilities, validate_instance, connect(session_cfg, &Credential), verify(&Credential), languages, voices }` and `TranslatorSession` (send audio / end stream / close, event stream). `ProviderRegistry` maps kind ids to `Arc<dyn ProviderKind>`.
- Audio contract for every provider kind: `TranslatorSession` accepts 16 kHz s16le mono and emits 24 kHz s16le mono; a kind with other native rates resamples inside its adapter, so capture and playback never change per provider.
- `SecretStore { get, set, delete }` returning `Credential`.
- `Credential`: opaque, not `Serialize`, `Debug`/`Display` print `[redacted]`; only `expose()` (used by provider kinds when building the request) returns the value; `same_value` compares two values by constant-time comparison of their SHA-256 digests. Credential values travel in a separate non-serializable request type (`AddKey { name, provider, tier, value: Credential }`), never in events or status.

Alternative: one crate per OS backend - rejected for now; cfg modules inside `lt-platform` are simpler and still additive.

### Engine actor and responsiveness

`EngineHandle` (Clone) sends commands over `mpsc` with `oneshot` replies. The actor loop never awaits slow I/O: long operations (connects, keyring, `pactl`, config writes, verification) run as spawned tasks that report back tagged with `run_id` / operation id; results for a retired run are dropped. Status and stop therefore answer immediately. Events go through `tokio::sync::broadcast` (capacity 1024) with `run_id` and a monotonically increasing `seq`; lagging subscribers get `Lagged(n)` and resync from `status()` which includes the latest `seq`.

Run lifecycle: `stop()` synchronously sets per-direction atomic "stopped" flags checked by the send path and by the RT playback callback (which then outputs silence), seals usage, and replies with the sealed usage - no platform call is on this path; stream deactivation (no draining) is requested right after and must finish within 200 ms; teardown (session close, task cancellation, stream destruction) continues in the background with a 2 s budget, after which remaining tasks are aborted and listed in the teardown result; blocking work (`spawn_blocking` for keyring/pactl) cannot be aborted, so its results are quarantined: they carry the old run id and have no access to sessions or outputs. The run lease is released only after teardown finishes or is aborted, so another process cannot start while old audio or sends can still happen; a same-engine switch starts the new run after the old teardown (at most 2 s). Self-ended runs publish `RunEnded { run_id, outcome: Stopped | Fatal(err), usage }`; the engine also retains the last terminal outcome, returned by `status()` as `last_outcome`, so a lagged subscriber can still learn why and how a run ended. Fatal errors (auth, permission, configuration) in any direction cancel the whole run (user decision).

### One active run per user: run lease

Files in `$XDG_RUNTIME_DIR/live-translate/` (on Linux with systemd always `/run/user/<uid>`, so one location per user across sessions; directory `0700`; if `XDG_RUNTIME_DIR` is unset, the engine refuses to start runs and to mutate devices, keys or config, with a clear error - fail closed):
- `run.lock` - exclusive `flock` held for the whole run including teardown (stable inode, never deleted).
- `run.json` - metadata `{pid, run_id, profile, endpoints, keys, providers}`, written atomically by the owner after it takes `run.lock`. A reader treats it as valid only if `run.lock` cannot be taken with a non-blocking attempt (otherwise it is stale).
- `state.lock` - short exclusive `flock` around every start, device/key/provider/profile mutation and draft apply, so "check active run, then mutate" cannot race with another process's start.
A second engine's start fails with "profile X runs in process N" (CLI exit 3). Mutations that touch any entity listed in another process's `run.json` (its profile, endpoints, keys, providers) are refused with the same message; only the owning process changes a running profile. Tests use two real `lt` processes (a fixture profile on fake backends via the in-process CLI library launched as a child) plus kill-the-owner and missing-runtime-dir cases.

### Config store

`serde` + `toml`, path from `directories::ProjectDirs`. All mutations go through one function: take exclusive `flock` on `config.toml.lock`, re-read and validate the file, apply the mutation, validate the whole result, write temp file in the same dir, `fsync`, `rename`, `fsync` the directory, release. A file that fails to parse or validate is never overwritten; mutations fail until the user fixes it or applies a full valid draft. Drafts carry the revision (hash of file bytes) they were exported from; applying a draft with a stale revision is rejected. All mutations run under `state.lock`.
- Key bindings live outside `config.toml`, in the engine-owned state file `$XDG_STATE_HOME/live-translate/keys.toml` (default `~/.local/state/live-translate/`, mode `0600`, never exported in drafts, not meant for hand editing): per `(provider id, key name)` a `secret_id` (random UUID; keyring account `secret/<secret_id>`, unambiguous, never reused), `approved_endpoints` (exact URLs), and a global `pending_delete` list of secret ids. A broken or replaced `config.toml` therefore never loses access to stored keys, and approvals cannot be granted by editing config or drafts.
- Atomic writes return `Committed`, `NotCommitted` (failed before rename, old file intact) or `Uncertain` (renamed but directory sync failed). On `Uncertain` the engine re-reads the file to learn which revision is visible and continues from that.
- Add key = write secret under a new id, then binding, then config entry. Replace = write the new secret under a new id, then switch the binding, then put the old id on `pending_delete`. Remove = remove the config entry and the binding (from then on the key cannot resolve), then put its id on `pending_delete`. Secrets are deleted only from `pending_delete`, and only ids no binding references; deletion is retried on every key command (garbage collection), so no failure can delete a referenced secret or revive a removed one. Env-only keys have no secret.
- Approval check: a key resolves only if its provider's current session and REST endpoint URLs equal the binding's `approved_endpoints`; any endpoint change, by command, draft or hand edit, blocks the key until `lt keys approve`.
- Devices: create = preflight, write config + persistence file (atomic writes), load modules, on module failure unload loaded ones and restore both files. Remove = unload modules (source then sink), then config + persistence file; on partial unload, files are kept and the device is reported "partially removed" so a retry completes it. Persist toggle = config + persistence file only. Reconciliation (orphan detection, persistence file regeneration from a valid config) runs only inside device commands and `lt devices reconcile`, never on engine construction or read-only commands.
- Drafts: a draft is a whole-file replacement checked against the revision (hash of the original bytes, valid even if they did not parse). Applying a draft diffs it against the current config and goes through the same guards as single commands: entities of a run in any process cannot change, keys cannot be dropped (use `lt keys remove`), and `devices` cannot change through drafts (device commands only, because they have live side effects). Repair of an unparsable file: the draft is validated on its own, run guards are checked against `run.json`, devices are taken as-is without live side effects (run `lt devices reconcile` afterwards); key bindings in `keys.toml` are untouched, so keys whose names and provider endpoints are unchanged keep working. Unknown provider kinds are availability diagnostics, not validation errors. Defaults are seeded only when the config file does not exist.

Config sketch:

```toml
auto_start = false
last_profile = "video"

[providers.gemini]
kind = "gemini-live"
# endpoint = "wss://..."             # optional session endpoint override
# rest_endpoint = "https://..."      # optional REST base (voices); required for REST ops when endpoint is overridden
# model = "gemini-4-live-translate"  # optional, with or without "models/"
price_in = 0.0053                     # USD per minute of input audio
price_out = 0.0315

[keys.paid]
provider = "gemini"
tier = "paid"
env = "GEMINI_API_KEY"
# secret_id and approved endpoints are kept by the engine in ~/.local/state/live-translate/keys.toml

[keys.free]
provider = "gemini"
tier = "free"
env = "GEMINI_API_KEY_FREE"

[[devices]]
id = "video_in"
kind = "sink"          # sink | mic
description = "Video-In"
persist = true

[[profiles]]
name = "video"
[[profiles.directions]]
source = "video_in"
target = "ru"
key = "free"
speed = 1.5
```

### Direction pipeline

```
PipeWire capture (RT thread) --rtrb--> capture pump (thread): 100 ms chunks + capture time
  --> drop-oldest queue (Mutex<VecDeque>, 50 chunks) + Notify
  --> gate state machine (core) driven by chunks and a 100 ms tick
  --> session task (provider): send audio / audioStreamEnd; receive events
  --> transcripts/usage --> engine events
  --> audio --> SpeechOutput (dsp) --> render thread --rtrb--> PipeWire playback (RT thread)
```

Gate (`lt-core`, pure): inputs `Chunk { captured_at, loud }` and `Tick { now }`; outputs `OpenSession { preroll }`, `Send(chunk)`, `EndStream`, `IdleClose`. All deadlines use `captured_at` of the last loud chunk, so a backlog of old chunks cannot extend them, and ticks make stalls count as silence. The silence clock is owned by the direction, not by the session, so reconnects do not reset it. The reconnect decision (`reconnect now` vs `wait for sound`) is a pure function of `now - last_loud` and idle close.

Session task: connect + `setupComplete` under a 10 s timeout; each send under a 5 s timeout (expiry = dropped connection); close under 2 s. Session admission: the first session of an idle direction opens only on a loud chunk; replacements (GoAway, drop) open only if the reconnect decision says so; stop and idle close cancel an in-flight handshake. GoAway: start the replacement immediately, route new chunks to it, let the old receiver drain until close or `min(timeLeft, 5 s)`; the provider adapter owns that cut (its event stream ends there), so the `GoAway` event carries no time. Output is ordered by session generation: audio of the replacement is held until the old session's drain ends, then appended; old audio arriving after the cut is dropped and counted as a warning. If the replacement is rejected with a quota error while the old session drains, the direction waits for the old session to close, then retries (never more than two sessions per direction). Replacement audio held during the drain counts toward the 30 s output capacity. Backoff: 1 s doubling, +/-20% jitter, clamped to 30 s, reset after a session that reached `setupComplete` and ran for 10 s. The runner keeps its current session as one state (waiting for sound / connecting / live / backoff) beside an optional draining session, which also records a retry deferred until it is gone. The engine actor keeps one record per running direction (definition, shared state, optional output, task), in A/B order. The 5 s input and 30 s output backlog limits are constants of the core audio contract.

Receive parsing: one `ServerMessage` struct with all top-level fields optional (not an enum), `#[serde(default)]`; an `error` object (structured error frame, as the SDK recognizes) is parsed and classified before anything else; other unknown fields are ignored; text and binary frames both parsed as UTF-8 JSON. Limits: tungstenite `max_frame_size` 16 MiB and `max_message_size` 32 MiB (exceeding them is a connection error, handled as retryable); each decoded audio part at most 8 MiB (larger parts dropped with a warning). Audio parts accepted only with `audio/pcm` at rate 24000 (missing rate treated as 24000), even byte length, valid base64. `interrupted` drops the queued, not yet played audio of that turn.

Usage: `sent` counts seconds of audio actually written to the socket (incl. pre-roll), `received` counts seconds of accepted output audio; totals live on the direction for the whole run. `usageMetadata` is logged at debug level for comparison with billing, not used for cost.

### Speech output: render thread, RT callback only copies

`lt-dsp` `PacedSpeechOutput`: incoming PCM (from async side) goes into a mutex-protected turn queue (capacity 30 s, overflow drops oldest whole turns with a warning). A dedicated render thread pulls from the turn queue, applies start-buffer rules (150 ms buffered / turn complete / 300 ms timeout), computes speed from the policy (backlog in seconds at base speed), runs Signalsmith Stretch, and pushes 10 ms blocks into an SPSC ring (`rtrb`) keeping at most 60 ms ahead. The PipeWire RT callback only copies from the ring and writes silence on underrun; no allocation, locking or C++ DSP in the RT thread. Fractional frame accounting keeps output length exact over time; stretcher latency is compensated by priming/flushing at turn boundaries. Capacity counts everything not yet played (turn queue + stretcher + ring); if a single open turn exceeds 30 s, its oldest audio is cut. Capture side: the RT capture callback writes into an `rtrb` ring of 1 s; when it is full, new samples are dropped and counted, the pump resynchronizes timestamps from PipeWire time, and the 5 s drop-oldest guarantee applies from the pump onwards.

Flush (part of `deactivate`): a generation counter (atomic) is bumped on flush; the render thread clears queue and stretcher (`reset`) and the RT callback discards ring blocks tagged with an old generation. On stop/switch the playback stream is additionally deactivated and destroyed (`pw_stream_flush(drain=false)` + disconnect), which drops audio queued inside PipeWire. The 200 ms bound is measured at the endpoint's monitor (sink monitor or virtual mic source) for graph quanta up to 2048 frames at 48 kHz.

Alternative: stretching inside the RT callback - rejected (C++ DSP cost and allocation in RT path).

### Time-stretch: Signalsmith Stretch

`signalsmith-stretch` 0.1.3 (C++ wrapper; build needs a C++14 compiler and libclang for bindgen on every target). Used directly by the renderer (`process(input, output)` with variable frame counts, `reset`, `input_latency`, `output_latency`); an interface is introduced when an alternative stretcher (for example pure-Rust WSOLA) is implemented.

### Linux audio: native PipeWire streams with strict routing

`pipewire` 0.10 with its main loop on a dedicated thread owning all streams and listeners; commands to it go through a `pipewire::channel`. Stream properties: `target.object=<node name>`, `node.dont-fallback=true`, `node.dont-reconnect=true` (WirePlumber linking policy: no fallback to the default device), plus `stream.capture.sink=true` when capturing a sink monitor. Audio is not passed through (capture discards, playback outputs silence) until the registry shows the stream linked only to the requested node; any later link change to another node closes the gate again and destroys the stream (fail closed). A registry watcher drives the 1 s retry / resume when the target disappears or reappears; core disconnects (PipeWire restart) and stalled streams (no process callback for 2 s) are separate triggers that rebuild the PipeWire connection. For an omitted output the actual default sink is resolved at start and on every default change, and rejected (direction stops with an error) if it would feed one of the profile's sources. Requested format S16LE mono at 16 kHz (capture) / 24 kHz (playback); the negotiated format is checked in `param_changed`; only the valid region of each SPA chunk is read; playback sets chunk `size`/`stride` correctly. An omitted output uses the default sink without `node.dont-fallback`.

Alternative: `pw-record`/`pw-play` subprocesses - emergency fallback only. `cpal` - rejected on Linux (cannot target a sink monitor by name); likely right for Windows/macOS later.

### Linux virtual devices via pipewire-pulse modules

`pactl` invoked with arguments as a vector (no shell). Sink: `module-null-sink sink_name=<id> sink_properties="device.description='<desc>' live-translate.managed=<id>"`. Microphone: null sink `<id>_play` (description `<desc> (output)`) + `module-remap-source master=<id>_play.monitor source_name=<id> source_properties=...`. Descriptions are restricted by the spec to characters that survive module-argument and `pulse.cmd` quoting; a single quoting function is used for both and is tested for spaces and non-ASCII. Listing via `pactl -f json list sinks|sources|modules`; the `live-translate.managed` property maps endpoints to managed ids and modules for removal (remove source first, then sink).

Create and remove follow the staged order in "Config store" (files first on create, modules first on remove). Persistence file: `~/.config/pipewire/pipewire-pulse.conf.d/live-translate-devices.conf` with a "generated by live-translate" header, regenerated from config on every change; the prototype's `live-translate.conf` is never touched. `pipewire-pulse` absence is detected and reported.

### Gemini provider kind

`tokio-tungstenite` 0.30 with feature `rustls-tls-webpki-roots` and `rustls` 0.23 using the `ring` crypto provider, installed once in `lt-bootstrap` (`CryptoProvider::install_default`); tests also install it. REST: `reqwest` 0.13 with `default-features = false`, features `rustls-no-provider` + `json` (rustls with the platform certificate verifier, using the installed ring provider; WS uses webpki roots), `redirect::Policy::none()`, timeouts 10 s. Both WS and REST clients are built by one constructor that tests call with an extra test root; the proxy-bypass test builds the production connector. Key approvals (see "Config store": `approved_endpoints` in `keys.toml`) block a key after any endpoint change until `lt keys approve <name>` or the settings UI confirmation; this applies to keyring and env values alike. Plaintext loopback endpoints are connected without any proxy (`no_proxy`, direct TCP) and the peer address is checked to be loopback before the request is sent. Endpoint and model come from the provider instance; REST base defaults to `https://generativelanguage.googleapis.com` only when the session endpoint is not overridden; otherwise REST operations need `rest_endpoint` and return `Unsupported` without it. Key verification uses the Live path: connect + setup (target language `en`, or the first language of the provider's fixed list if `en` is absent; no voice) + wait for `setupComplete` (no audio, so nothing billed), then close; failures are classified from HTTP upgrade status (401/403/404/429), close codes and reasons into invalid key / permission / model-config / quota / network-TLS. All error texts pass through a sanitizer that replaces the credential value with `[redacted]`. Languages: static table compiled from `docs/reference/gemini-live-translate.md`. Voices: paginated `type=prebuilt`, matched by primary language subtag; the voices command takes an optional key name (rejected if it belongs to another provider) and otherwise uses the first key of the provider (config order) that has a resolvable value.

### Secrets

`keyring` 4.2 with default features (zbus-based Secret Service on Linux, so no `dbus-devel` build dependency), service `live-translate`, account `secret/<secret_id>` (ids from `keys.toml`). Precedence: keyring value, else non-empty env var; keyring errors other than "no entry" (no session bus, locked, denied, timeout) fall back to env with a warning, or fail with a message suggesting the env variable. `.env` files are not read by the app.

### Errors, logging, tests

`thiserror` in libraries, `anyhow` only in binaries; `tracing` for logs. WebSocket handshakes use `tokio-tungstenite`'s client handshake over the verified TCP/TLS stream, and binaries install `lt_bootstrap::log_filter` (default `warn`, honoring `RUST_LOG`, with the `tracing-log` bridge) which unconditionally pins `tungstenite` and `tokio_tungstenite` to `error` so dependency handshake and frame logs never record credentials. The CLI prints user-facing lines from engine events. Tests:
- `lt-core`: gate (including stalls, stale chunks, deadline boundaries, reconnect decision), validation (every rule incl. NaN and loops), pacing policy, cost.
- `lt-dsp`: offline renderer tests with known tones (duration tolerance, pitch via zero crossings, gap detection), flush generation, overflow.
- `lt-gemini`: fake WS server on loopback (plain and TLS with a test CA, plus an untrusted-cert case), SDK-derived JSON fixtures, error classification, redaction with a sentinel key.
- `lt-engine`: fake ports (audio, provider kinds incl. transcript-only and no-voice, secrets, devices) with a paused tokio clock for timing logic and real-time tests for the hang/responsiveness cases; lease and config concurrency with temp dirs.
- `lt-cli`: in-process tests of `lt_cli::run` with a bootstrap-free engine on fakes; one process test that `lt --help` runs.
- `lt-platform` Linux: `#[ignore]` integration tests on the real PipeWire host using a simple tone `BlockSource`.
- `lt-bootstrap`: `#[ignore]` integration test of the concrete chain (capture -> `PacedSpeechOutput` -> PipeWire playback -> virtual mic), since only bootstrap may depend on both dsp and platform.
- Dependency-boundary test over `cargo metadata`.

## Risks / Trade-offs

- [pipewire-rs is low-level and changes between versions] -> isolated in `lt-platform/src/linux/audio.rs`; subprocess fallback behind the same trait.
- [Live Translate wire details may change in v1beta] -> one module of wire types with SDK-derived fixtures; compare against the Python SDK when updating.
- [WirePlumber properties for strict routing may not be honoured in every setup] -> registry verification of actual links after connect, fail closed.
- [signalsmith-stretch needs C++ toolchain and libclang per target] -> the stretcher is used in one place of the renderer, where a pure-Rust WSOLA replacement would go.
- [Secret Service may be absent (minimal desktops, SSH)] -> env fallback with clear errors; no plaintext storage.
- [Free tier data use] -> data-use note on free keys; acceptance runs use public, non-sensitive audio.
- [Two engines (CLI + tray) share config] -> file lock + revision checks; run lease prevents two active runs.

### Known limitations (deferred after code review)

Accepted for the first version; revisit if they show up in practice.

- Feedback loops through virtual devices created outside the app (a remapped source over a sink monitor) are not detected; validation and the avoid list only know managed devices.
- After a managed endpoint disappears, an unrelated endpoint that takes the same name can be picked up on recovery.
- Key storage is not crash-journaled: a failed directory sync followed by a system crash can leave a binding that points to a deleted secret, or a removed key whose binding survives.
- Lease metadata updates and unused-adapter teardown run on the actor; a stalled fsync delays status and stop.
- A key check can still use a key that another process removed while the check was running.
- Output budget across GoAway generations is counted in received time, not playback time; overflow drops whole packets. A block that spans two turns is attributed to the later one, so interrupting it can clip the tail of the earlier turn.
- Capture discontinuities are not marked inside the ring buffer; samples already queued before a disconnect can still be assembled after it.
- A default output route becomes active before the lease publishes it, so another process can briefly see it as unused.
- Startup cancellation by shutdown and status during preparation have small gaps in lifecycle events.
- An HTTP error body that arrives after the upgrade response headers is not read; classification then relies on the status code. `Connection` header token lists other than a single `Upgrade` are rejected by the WebSocket library.
- If the engine cancels a pending read exactly at a GoAway cutoff, the warning about discarded late audio can be lost.
- A config change committed during startup is applied after the prepared run when its notification has not reached the actor yet; the run is then restarted.

## Migration Plan

1. Build and verify the Rust CLI alongside the prototype. Device names may differ; the Rust persistence file has its own name, so both persistence files can coexist.
2. When switching: run the prototype's `teardown` (removes its devices and its own `live-translate.conf` only), then create devices with `lt devices add-*`.
3. Keys: keep the env vars (fallback works) or `lt keys add`.
Rollback: the prototype in `prototype/` keeps working independently; `lt devices remove` cleans up Rust-created devices.
