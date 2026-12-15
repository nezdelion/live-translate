# end-to-end-testing Specification

## Purpose
Verifies the shipped `lt` binary end to end on a private audio server with a local fake translation provider, covering the full user journey from first start and the corner cases of every step, without touching the user's audio, data, keyring or network.

## Requirements

### Requirement: Private audio server
Each test SHALL run against its own PipeWire, WirePlumber (no hardware monitors) and pipewire-pulse started under the test's temp root with config files chosen by the harness, not host drop-ins. The suite SHALL NOT load modules into, create streams on, or restart the user's audio server.

#### Scenario: Test talks only to its own server
- **WHEN** a test's audio server is ready
- **THEN** the Pulse and native sockets `lt` and the helpers use are under the test root, the daemons read only the harness's config directory, a probe sink loaded through Pulse appears in the same native graph, and the graph has no hardware node

#### Scenario: Test helpers cannot fall back
- **GIVEN** a spare sink in the graph
- **WHEN** a test player targets an endpoint that is absent or disappears
- **THEN** the player fails or stops and is never linked to the spare sink

### Requirement: Isolated files and processes
Each `lt` process SHALL run with a cleared environment and its own `HOME`, config, state, data, runtime and temp directories under the test's root. Every child process and its process group SHALL be stopped and reaped when its test ends, passes or fails, and all processes of the suite SHALL die with the test runner (PID namespace).

#### Scenario: User's lt is running
- **GIVEN** the user runs `lt run` with their own config
- **WHEN** the suite runs
- **THEN** both work: the suite's run lease, config and keys are separate, and the user's run continues untouched

#### Scenario: Test fails half-way
- **WHEN** a test panics after starting the audio server, `lt` and a recorder
- **THEN** all of them have exited when the test is reported, and the test report names any process that had to be killed

#### Scenario: Runner killed
- **WHEN** the test binary is killed with SIGKILL while a test has `lt`, the audio server and a grandchild holding its output open
- **THEN** no process of that run remains and its temp files are removed by the wrapper

#### Scenario: Drafts stay inside
- **WHEN** `lt config edit` leaves a stale draft
- **THEN** the draft is inside the test's temp directory

### Requirement: No real network
Tests SHALL run in their own network namespace with only loopback, and SHALL fail before doing anything when the namespace is the caller's or another link exists. Key values SHALL be dummy texts chosen by the test.

#### Scenario: Unreachable address
- **GIVEN** a key with a dummy value approved for the endpoint under test
- **WHEN** the endpoint is `wss://192.0.2.1/ws` (no route in the namespace) or `ws://127.0.0.1:<port>/ws` on a port held bound without listening, and `lt keys check` runs
- **THEN** the check reports a network error (not "not approved") for that key and exits 1

#### Scenario: Started outside the namespace
- **WHEN** the e2e target runs without `scripts/e2e`
- **THEN** every test fails at once naming `scripts/e2e`

### Requirement: Private secret store
Tests that store keys SHALL use a private session bus and `gnome-keyring-daemon` started for the test, passed to `lt` by explicit bus address, and SHALL wait until the Secret Service is owned by that daemon and its default collection is unlocked before the first `lt`. Missing tools SHALL fail the suite, not skip tests.

#### Scenario: Stored key round trip
- **WHEN** `lt keys add work --tier free` reads a value from stdin and a new `lt` process then uses the key
- **THEN** the fake provider sees the matching value from the private store, and the Secret Service owner `lt` talked to is the test's daemon

#### Scenario: Keyring stopped
- **GIVEN** key `work` stored and env variable `W` set to a different dummy as its fallback
- **WHEN** the test's keyring is stopped and a new `lt` run starts
- **THEN** the fake sees `W`'s value and `lt` warns that the stored value is unavailable

### Requirement: Fake provider
The suite SHALL provide a fake Gemini Live server on loopback speaking the wire format the app uses. It SHALL answer each loud utterance with a tone of equal length whose pitch encodes the target language, send transcripts, one turn completion per utterance and usage, and record per session the setup, per frame the samples and band levels, stream ends and the end.

#### Scenario: Which source fed which direction
- **GIVEN** a duplex run where source A plays 300 Hz and source B plays 600 Hz
- **WHEN** the run ends
- **THEN** in the steady loud part of A's utterances the `en` session received 300 Hz above the threshold, in all of its frames 600 Hz stayed below the ceiling, and the `ru` session the opposite

#### Scenario: Quiet frames get no answer
- **WHEN** the client sends pre-roll and hangover frames below the gate
- **THEN** the fake answers only the loud part of the utterance

### Requirement: Scriptable provider failures
The fake SHALL be scriptable before the upgrade by attempt number and key match (fail the upgrade), and after setup by session, target and key match: reject key, deny permission, quota, bad config, withhold the setup ack, drop cleanly or abnormally, GoAway with a tail, delay, burst, echo the key. Each behavior SHALL be verified with a local client first.

#### Scenario: Reject only direction B's key
- **GIVEN** a script rejecting the key of sessions with target `ru`
- **WHEN** sessions for `en` and `ru` open
- **THEN** the `en` session works and the `ru` session gets the 401-equivalent error

### Requirement: Audio checks
The suite SHALL play tones with native PipeWire tools pinned to their target without fallback, record continuously around each step after the recorder is linked, measure loudness per 5 ms and band energy per 50 ms, and require expected bands above a threshold and forbidden bands below a ceiling.

#### Scenario: Recorder gap is not silence
- **WHEN** a recorder's target disappears and the recording has no PCM for that time
- **THEN** a check for silence over that time fails as "no recording", not passes

#### Scenario: Leak under a louder signal
- **GIVEN** a recording of 880 Hz with a quieter 440 Hz mixed in
- **WHEN** it is checked as "880 Hz only"
- **THEN** the check fails naming 440 Hz

### Requirement: Fresh install
On a fresh sandbox the read-only commands SHALL succeed without creating any file, and `lt keys check` with no key values SHALL report each default key as having no value, exit 1 and open no connection.

#### Scenario: Read-only commands
- **WHEN** `lt providers list`, `lt profiles list`, `lt keys list` and `lt devices list` run with no config file
- **THEN** they succeed, show the default provider and keys `paid` and `free`, and no `lt` file (config, bindings, persistence, lease) exists afterwards

### Requirement: Happy-path chain
One ordered test SHALL walk the user journey from no config: devices, an env key and a stored key, pointing the provider at the fake and approving keys, `keys check`, profiles `video` and `call` through `lt config edit`, the video run, `lt run` without a name, the duplex run, an ad-hoc run, then cleanup until no devices or profiles remain.

#### Scenario: Keys checked against the fake
- **GIVEN** keys `e2e_env` and `e2e_stored` approved for the fake endpoint, and `paid`/`free` with dummy env values also approved
- **WHEN** `lt keys check` runs
- **THEN** every key is reported valid, the fake saw one setup per key with the matching value, and the exit code is 0

#### Scenario: Video run
- **GIVEN** profile `video` from a virtual sink to `ru` with speed 1.0, output a test sink, idle close 10 s
- **WHEN** after 3 s of silence a 300 Hz tone plays for 3 s, pauses 3 s, plays 3 s, then nothing for 15 s, then 3 s again, and the run is interrupted after that answer is heard
- **THEN** no session opens during the first silence; one session serves both first tones, receiving 300 ms of pre-roll before each and one `audioStreamEnd` after the hangover of the pause; it closes 10 s +/- 1 s after the last loud frame; a second session answers the last tone; the output carries 440 Hz only during answers; transcripts print; summary totals match the fake's PCM; exit 0

#### Scenario: Duplex run
- **GIVEN** profile `call`: A from sink `mic` to `en` into virtual microphone `vmic`, B from sink `call_in` to `ru` into a test sink
- **WHEN** phases A-only, B-only, A+B and both silent play in turn, with different durations for A and B
- **THEN** in each phase's steady window the fake received the expected sample count with the active source's band for each fed direction and none or only quiet frames for the other; each active output carries its band for at least the answer length the fake sent minus the latency tolerance; outside answer tails, `vmic` carries 880 Hz only while A's answer plays and the test sink 440 Hz only while B's does, the other band stays below the ceiling throughout, both are silent in the silent phase (with valid recordings), and the summary's totals for A and B match the PCM the fake received and sent for each

### Requirement: Last profile tracking
The suite SHALL check that `lt run` without a name fails with exit 2 before any named run and after the last profile is deleted, starts the last successfully started named profile otherwise, keeps it across an ad-hoc run, and follows its rename.

#### Scenario: Rename keeps last profile
- **GIVEN** `video` ran last and was renamed to `film`
- **WHEN** `lt run` runs without a name
- **THEN** profile `film` starts

### Requirement: Repeated commands
For each mutating command the suite SHALL run it twice with the same parameters and check, per a table giving the start state and both expected results, exit code, output, bytes of config, bindings and persistence, and the relevant graph objects. The second call of a creating command SHALL fail naming the entry, change nothing and not read a key value.

#### Scenario: Same stored key twice
- **WHEN** `lt keys add work --tier free` runs a second time with stdin left open and empty
- **THEN** it exits 1 naming `work` at once, without waiting for input

#### Scenario: Same sink twice
- **WHEN** `lt devices add-sink e2e_in` runs twice
- **THEN** the second call exits 1 naming `e2e_in` and the graph has exactly one `e2e_in`

#### Scenario: Same device removed twice
- **WHEN** `lt devices remove e2e_in` runs twice
- **THEN** the second call exits 1 naming `e2e_in` and nothing changes, and with `--if-exists` it exits 0 and nothing changes

#### Scenario: Unchanged draft saved again
- **WHEN** `lt config edit` is saved without changes
- **THEN** it reports no changes, exits 0 and the config bytes are unchanged

#### Scenario: Run again after stop
- **GIVEN** `lt run video` was interrupted
- **WHEN** it runs again with the same input
- **THEN** it translates as before and the fake sees a new session

### Requirement: Conflicting settings
The suite SHALL check that each conflicting or invalid setting is rejected with an error naming the conflict and leaves config and graph unchanged: name clashes, invalid ids and descriptions, two directions on one source, capture loops, unknown keys, unsupported languages, out-of-range or NaN numbers, plain `ws://` off loopback, and a draft changing devices.

#### Scenario: Loop through a virtual microphone
- **WHEN** a draft defines A outputting to microphone `vmic` and B capturing `vmic`
- **THEN** applying fails describing the loop and the config file is byte-for-byte unchanged

### Requirement: Drafts
The suite SHALL check an invalid draft (errors listed, reopen declined, draft deleted), an editor closed without saving, and a stale draft after another process changed the config between export and apply (rejected, the other change kept, draft path printed and the draft reusable).

#### Scenario: Stale draft
- **GIVEN** the editor script has the draft open and signals the test
- **WHEN** another `lt` process adds a device and the editor then saves a valid draft
- **THEN** applying is rejected, the device stays, and the draft's profile change applied through a fresh `lt config edit` succeeds with both changes kept

#### Scenario: Two drafts from one revision
- **WHEN** two `lt config edit` processes export the same revision and both save different valid changes
- **THEN** exactly one applies and the other is rejected as stale

### Requirement: Key values and replacement
The suite SHALL check with distinct dummy values which value reaches the fake: stored versus env fallback, before and after `--replace` (tier, env and approval kept), a key with no value failing at start with a hint, the warning for two tiers sharing one value, and removal refused while a profile uses the key.

#### Scenario: Replace changes the value only
- **GIVEN** stored key `work` with value V1, approved
- **WHEN** `lt keys add work --replace` stores V2 and a run starts
- **THEN** the fake sees V2, and `lt keys list` shows the same tier, env and approval as before

### Requirement: Key check results
The suite SHALL check that `lt keys check` prints one line per key with the right kind (valid, invalid key, permission denied, configuration error, quota, network, no value, not approved), exits 1 if any key fails, and opens no connection for keys failing locally.

#### Scenario: Mixed results
- **GIVEN** keys `good`, `bad` (fake rejects it) and `empty` (no value)
- **WHEN** `lt keys check` runs
- **THEN** it prints valid, invalid key and no value for them, exits 1, and the fake saw no connection for `empty`

### Requirement: Endpoint approval
The suite SHALL check that changing a provider's session or REST endpoint blocks every key of that provider until each is approved, that approving one key does not unblock another, and that `keys add --replace` and `config edit` never approve by themselves.

#### Scenario: Endpoint changed
- **GIVEN** keys `a` and `b` approved for the fake on port P
- **WHEN** the endpoint changes to port Q, `a` is approved and runs with `a` and `b` start
- **THEN** the run with `a` works, the run with `b` exits 1 with "not approved", and the fake on Q saw no setup with `b`'s value

### Requirement: Secret values never leak
The suite SHALL run a chain subset covering env and stored keys, `keys check`, a run and a provider error with `RUST_LOG=trace` and marker key values, with the fake echoing the received key in a transcript and then an error, and check no marker appears in any output or test-root file except the keyring's. Raw output is kept in memory and masked before it is printed.

#### Scenario: Echoed key
- **WHEN** the fake sends a transcript containing the received key, then an error whose text contains it
- **THEN** `lt` prints the transcript and then the error, each with `[redacted]` in place of the key

### Requirement: Concurrent processes
The suite SHALL check against an active run in another process: a second `lt run` exits 3 naming profile and pid; removing a device or key used only by that run, or renaming its profile, exits 3 naming the run and works after it stops; a SIGKILLed run does not block the next; a second `devices add-sink` started while the first is held inside its transaction waits and then also persists.

#### Scenario: Second run
- **GIVEN** `lt run video` is translating
- **WHEN** `lt run call` starts in another process
- **THEN** it exits 3 naming `video` and its process id, and `video`'s output has no gap longer than 200 ms

### Requirement: Fatal provider errors
The suite SHALL check that a rejected key, denied permission or configuration error on one direction stops all directions while the other plays a long answer with over 1 s left: exit 1, the error names its kind, direction and key, queued audio stops within 200 ms of the error, no further connection, summary printed.

#### Scenario: Invalid key in duplex
- **GIVEN** duplex profile `call`, A playing a marked 5 s burst with over 1 s left, and the fake rejecting B's key
- **WHEN** sound plays into B's source
- **THEN** both directions stop, A's output is silent within 200 ms, `lt` exits 1 naming B and its key, and the fake sees no further connection

### Requirement: Reconnects
The suite SHALL check: an abnormal drop of a session older than 10 s during sound or a short pause reconnects at once; an abnormal drop or a clean close by the service within 10 s of setup retries with backoff and a warning; failed upgrades retry with growing delays and a warning each; a withheld setup ack fails after 10 s and retries; after idle close nothing connects until sound.

#### Scenario: Drop during a short pause
- **GIVEN** idle close 10 s and a session stable for 15 s
- **WHEN** the fake drops it 3 s after the last loud frame
- **THEN** a new session opens without waiting for sound

### Requirement: GoAway handover
The suite SHALL check with an input of 20 ms slots in a non-repeating frequency sequence and per-session output pitch that on GoAway during sound a new session opens, the slot sequence is split between sessions without loss or repeat, the old session's tail plays fully before new audio, and with over 5 s left the old session is cut off after 5 s.

#### Scenario: GoAway during sound
- **GIVEN** the old session sends a marked 1 s tail after GoAway with 3 s left and closes once the new session has sent its first answer chunk
- **WHEN** GoAway arrives while the input plays
- **THEN** the slots decoded from both sessions' frames, concatenated, are the sequence played with at most one partly filled slot at the boundary, and the output plays the tail marker then session 2's pitch with a gap under 300 ms and no tail marker after it

### Requirement: Stopping at awkward moments
The suite SHALL send SIGINT after observing the state: setup recorded with ack withheld, a marked burst playing with over 1 s left, or the backoff warning printed while sound continues; and check exit code, summary, output silent within 200 ms, the marker not replayed by the next run, and no retry where a control run shows one.

#### Scenario: Stop during backoff
- **GIVEN** upgrades failing and the backoff warning printed
- **WHEN** SIGINT arrives
- **THEN** `lt` exits with the summary and the fake sees no upgrade attempt until the upper bound of the next delay with jitter, while the same scenario without SIGINT shows that attempt

### Requirement: Endpoints changing during a run
The suite SHALL check that unloading a running profile's source or output module reports `source unavailable` or `output unavailable`, that `lt`'s streams link to no other endpoint during the outage (registry events, spare endpoints present), and that playback of pending audio resumes within 1 s of the endpoint returning.

#### Scenario: Output removed and recreated
- **GIVEN** a video run playing into test sink `out`
- **WHEN** `out` is unloaded for 5 s while the tone plays and is then recreated
- **THEN** `output unavailable` is printed, no link from `lt`'s playback stream to any other node appears meanwhile, and `lt`'s link to `out` and the marked pending tail (queued before the return, with new answers withheld) are back within 1 s of the node's return, measured in PCM by a recorder that linked to the new node within 100 ms of its return and of `lt`'s link

### Requirement: Devices at start
The suite SHALL check that starting a profile recreates its missing managed devices, including a microphone with one half missing, and that a missing foreign endpoint fails the start naming it, before any module is created, any setup reaches the fake, or the run lease is kept.

#### Scenario: Foreign endpoint missing
- **GIVEN** a profile using foreign sink `ext` and managed sink `in`, both absent
- **WHEN** the profile starts
- **THEN** it fails naming `ext`, `in` was not created, the fake saw no connection, and the next `lt run` is not blocked

### Requirement: Device rollback
The suite SHALL check with a `pactl` shim failing chosen calls on the test's server: a persistent microphone whose second module fails leaves no half and config and persistence bytes unchanged; removing a persisted microphone whose second unload fails reports a partial device with its sink left and both files intact, and a repeat removal clears all of them; an operation needing a foreign persistence file fails.

#### Scenario: Second half fails
- **GIVEN** a known persistence file and the shim failing the second `load-module`
- **WHEN** `lt devices add-mic vm --persist` runs
- **THEN** it exits 1, the graph has neither `vm` nor `vm_play`, config and persistence bytes are unchanged, and the same command then succeeds

### Requirement: Persistence across a server restart
The suite SHALL check on the private server that a persistent device exists after the server restarts without `lt` running, a non-persistent one does not, and turning persistence off removes it from the next restart.

#### Scenario: Persistent device survives restart
- **GIVEN** `in` persistent and `tmp` not
- **WHEN** the private audio server restarts
- **THEN** `in` exists and `tmp` does not

### Requirement: Base speed
The suite SHALL check with burst answers that playback length scales with the direction's base speed while the pitch is kept.

#### Scenario: Pitch preserved at base speed 1.5
- **GIVEN** a direction with base speed 1.5 and the fake answering each utterance with one 0.9 s burst
- **WHEN** an utterance is translated
- **THEN** the output plays 0.6 s +/- 10% at 440 Hz +/- 2%, and 0.9 s +/- 10% at speed 1.0

### Requirement: Real-key smoke
The suite SHALL include one opt-in test in its own target, outside the local suite's command and namespace, that runs only by exact name with an explicit opt-in variable, sends a short public-domain speech sample to the real provider with the user's key, and checks that a session opens, audio and transcripts arrive and the run stops cleanly.

#### Scenario: Not run by default
- **WHEN** the local suite or `cargo test --workspace -- --ignored` runs without the opt-in variable
- **THEN** the real-key test does not connect anywhere
