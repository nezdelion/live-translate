## ADDED Requirements

### Requirement: Direction switch
The engine SHALL provide `set_direction_enabled(profile, id, enabled)`, which saves only that direction's `enabled` under the same validation, locking and other-process rules as any profile save, and applies it to the running profile like any other edit. An unknown profile or id SHALL fail naming it. Setting the value it already has SHALL succeed without restarting anything.

#### Scenario: Switch off from the tray
- **GIVEN** profile `home` runs `call_out` and `tv`
- **WHEN** the tray calls `set_direction_enabled("home", "call_out", false)`
- **THEN** the config stores `enabled = false` for `call_out`, `call_out` stops, and `tv` keeps running

#### Scenario: Unknown direction
- **WHEN** a frontend calls `set_direction_enabled("home", "radio", true)` and `home` has no direction `radio`
- **THEN** the command fails naming direction `radio` and nothing changes

### Requirement: Run end
A run SHALL end by itself with a fatal outcome carrying every direction's usage when at least one direction is enabled and every enabled direction is in `error`, in whatever order that happened; otherwise it SHALL stay active until stopped. Disabling every direction SHALL NOT end the run; it stays active with all directions `off` until stopped. The final usage and outcome SHALL list every direction that ended with a fatal error during the run, even if it was restarted later.

#### Scenario: Last direction fails
- **GIVEN** profile `home` runs only `tv`; `call_out` already ended with a rejected key
- **WHEN** `tv`'s key is rejected too
- **THEN** the run ends with a fatal outcome naming `tv` and its key, with the usage of both directions

#### Scenario: Healthy row switched off
- **GIVEN** `call_out` is in `error` after a rejected key and `tv` runs
- **WHEN** the user disables `tv`
- **THEN** the run ends with a fatal outcome naming `call_out`

#### Scenario: All rows off
- **GIVEN** profile `home` runs `call_out` and `tv`
- **WHEN** the user disables both
- **THEN** the run stays active, status shows both `off`, and enabling one starts it

### Requirement: Usage across direction restarts
Usage of a direction SHALL accumulate under its id across restarts. Usage recorded before a change of the direction's key or provider SHALL keep the tier and provider it was recorded with for cost estimates, and the prices in effect when that change happened. Usage of a direction removed during the run SHALL stay in the run totals and the final usage under its id.

#### Scenario: Key changed from paid to free
- **GIVEN** `tv` sent 10 minutes on a paid key
- **WHEN** the user switches `tv` to a free key and it sends 5 more minutes
- **THEN** `tv` reports 15 minutes sent and the cost of the first 10 minutes only

#### Scenario: Removed direction
- **GIVEN** `tv` sent 3 minutes
- **WHEN** the user removes `tv` from the running profile and later stops the run
- **THEN** the final usage lists `tv` with its 3 minutes

### Requirement: Loop check for a starting direction
A direction started during a run SHALL be checked for feedback loops together with the running directions, through the resolved default output and passthroughs. If it would close a loop, that direction SHALL report the loop and not start; running directions SHALL NOT be affected.

#### Scenario: Enabling a direction that would capture another's output
- **GIVEN** `call_in` runs and plays into the default output `hdmi`
- **WHEN** the user enables `tv` with input `hdmi`
- **THEN** `tv` reports the loop and does not start, and `call_in` keeps playing

## MODIFIED Requirements

### Requirement: Event stream
The engine SHALL publish events to any number of subscribers: run state changes per direction (off, stopped, starting, idle, translating, reconnecting, source unavailable, output unavailable, error), transcripts, end of turn, usage updates at least every 5 seconds while translating, warnings and errors. Direction events SHALL name the direction by its id (`adhoc` for an ad-hoc run). Each event SHALL carry the run id and a sequence number.

#### Scenario: Two subscribers
- **WHEN** the tray and a log window both subscribe and keep up
- **THEN** both receive every event in the same order

#### Scenario: Slow subscriber
- **WHEN** a subscriber stops reading events
- **THEN** the engine does not block; that subscriber loses the oldest events, receives a "lagged" marker with the count lost, and can resynchronize from a status snapshot carrying the latest sequence number

#### Scenario: Direction id in events
- **WHEN** direction `tv` of the running profile starts translating
- **THEN** the state event names direction `tv`

### Requirement: One active run per user
The engine SHALL run at most one profile at a time, and only one engine per user SHALL have an active run. Starting while this engine runs SHALL behave as a switch; starting while another process runs SHALL fail with an error naming that profile and process. Each enabled direction SHALL start independently: a direction that cannot start SHALL report an error while the others run; the start SHALL fail as a whole only when the profile has no enabled direction or none of them starts.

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
- **WHEN** `lt` renames `video`, edits its provider, removes its key or switches one of its directions
- **THEN** the change is refused with an error naming profile `video` and the owning process

#### Scenario: One direction fails to start
- **GIVEN** profile `home` with directions `call_out` and `tv`, where `tv`'s non-managed output is missing
- **WHEN** the profile starts
- **THEN** `call_out` runs and `tv` reports an error naming the missing endpoint

#### Scenario: Start fails
- **WHEN** no enabled direction of a profile can start (missing key, missing device), or none is enabled
- **THEN** no direction of it keeps running, the engine is stopped, and an error event explains the cause

### Requirement: Status snapshot
The engine SHALL return a status snapshot on request: run id and profile name or none, every direction of the running profile in profile order with its id and state (`off` when disabled), usage and estimated cost per direction and in total since the run started, the usage and estimated cost of each direction removed during the run under its id, and the latest event sequence number.

#### Scenario: Status while idle
- **GIVEN** profile `video` is running and the video is paused
- **WHEN** status is requested
- **THEN** it shows profile `video`, direction `tv` in state `idle`, and the usage so far

#### Scenario: Status with a disabled direction
- **GIVEN** profile `home` runs with `call_out` disabled
- **WHEN** status is requested
- **THEN** it lists `call_out` as `off` with the usage it had before it was disabled, if any, and `tv` with its state

#### Scenario: Status after removing a direction
- **GIVEN** direction `tv` used 3 minutes and was then removed from the running profile
- **WHEN** status is requested
- **THEN** `tv` is not among the profile's directions and is listed among removed directions with its 3 minutes and cost
