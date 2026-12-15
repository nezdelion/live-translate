# engine-api Specification

## Purpose
Gives every frontend (CLI, tray GUI, future replacements) one control surface for the app, so frontends never touch audio, platform or translation-provider code and can be swapped freely.

## Requirements

### Requirement: Single control surface
The engine SHALL expose every operation defined by the other capabilities (devices, providers, keys, profiles, general settings, config drafts, language and voice catalogs, run control: start named / ad-hoc / last, stop, switch) plus status and shutdown, as typed commands. Frontends SHALL need nothing else to offer the full feature set.

#### Scenario: Frontend parity
- **WHEN** a feature is available in one frontend
- **THEN** it is implemented as engine commands and events, usable by any other frontend without new engine code

#### Scenario: Ad-hoc run
- **WHEN** a frontend starts an ad-hoc direction (source, target, key, options) without a profile name
- **THEN** it runs like a one-direction profile, nothing is saved, and the last profile is unchanged

### Requirement: Event stream
The engine SHALL publish events to any number of subscribers: run state changes per direction (stopped, starting, idle, translating, reconnecting, source unavailable, output unavailable, error), transcripts, end of turn, usage updates at least every 5 seconds while translating, warnings and errors. Each event SHALL carry the run id and a sequence number.

#### Scenario: Two subscribers
- **WHEN** the tray and a log window both subscribe and keep up
- **THEN** both receive every event in the same order

#### Scenario: Slow subscriber
- **WHEN** a subscriber stops reading events
- **THEN** the engine does not block; that subscriber loses the oldest events, receives a "lagged" marker with the count lost, and can resynchronize from a status snapshot carrying the latest sequence number

### Requirement: Responsive commands
The engine SHALL answer status and stop within 100 ms even while another operation (network, keyring, audio server, config) is slow or hanging; long operations SHALL run outside the command loop and their late results from a stopped run SHALL be ignored.

#### Scenario: Hanging connect
- **WHEN** a session connect hangs and the user requests status, then stop
- **THEN** status answers immediately and stop completes without waiting for the connect

### Requirement: One active run per user
The engine SHALL run at most one profile at a time, and only one engine per user SHALL have an active run. Starting while this engine runs SHALL behave as a switch; starting while another process runs SHALL fail with an error naming that profile and process.

#### Scenario: Switch profile
- **GIVEN** profile `video` is running
- **WHEN** the user starts profile `call` in the same app
- **THEN** `video` is stopped (pending audio discarded, sessions closed), then `call` starts, and events show the transition

#### Scenario: Second process
- **GIVEN** `lt run video` is running
- **WHEN** the user runs `lt run call` in another terminal
- **THEN** it fails with an error naming profile `video` and its process id, and `video` keeps running

#### Scenario: Change to another process's run
- **GIVEN** the tray app runs profile `video`
- **WHEN** `lt` renames `video`, edits its provider, or removes its key
- **THEN** the change is refused with an error naming profile `video` and the owning process

#### Scenario: Start fails
- **WHEN** a profile fails to start (missing key, missing device)
- **THEN** no direction of it keeps running, the engine is stopped, and an error event explains the cause

### Requirement: Run outcome and final usage
Stop SHALL immediately stop sending and silence the output without waiting for the audio server, then return the run's final usage while teardown finishes in the background within 2 seconds; the run counts as active (for the per-user rule) until teardown ends. A run that ends by itself SHALL publish a final outcome event, and the last terminal outcome SHALL also be retrievable from status.

#### Scenario: Fatal end
- **WHEN** a run ends because a key is rejected
- **THEN** a final outcome event carries the fatal error and the usage of every direction

#### Scenario: Missed final event
- **WHEN** a lagging subscriber misses the final outcome event
- **THEN** status reports no active run and the last outcome with its error and usage

### Requirement: Status snapshot
The engine SHALL return a status snapshot on request: run id and profile name or none, per-direction state, usage and estimated cost since the run started, and the latest event sequence number.

#### Scenario: Status while idle
- **GIVEN** profile `video` is running and the video is paused
- **WHEN** status is requested
- **THEN** it shows profile `video`, direction state `idle`, and the usage so far

### Requirement: Graceful shutdown
On shutdown the engine SHALL stop the run, close sessions and emit the final usage within 2 seconds; work still unfinished at the deadline SHALL be abandoned and reported in the shutdown result.

#### Scenario: Quit while translating
- **WHEN** the frontend requests shutdown while translating
- **THEN** sessions close, the final usage is emitted, and the engine stops within 2 seconds

#### Scenario: Stuck close
- **WHEN** a session close does not complete
- **THEN** shutdown still finishes within 2 seconds and its result reports the abandoned close

### Requirement: Headless operation
The engine SHALL work without any GUI or display server. Commands that touch audio need a reachable audio server, and storing keys needs a secret store; other commands need neither.

#### Scenario: No display
- **WHEN** the engine is used from the CLI over SSH without a display
- **THEN** listing profiles, providers and keys and verifying env-provided keys work
