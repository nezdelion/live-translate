# speech-playback Specification

## Purpose
Plays translated speech to the direction's output without gaps or growing delay, adapting speed for sped-up video and for backlog that builds up when the service delivers audio in bursts.

## Requirements

### Requirement: Continuous output stream
While the direction runs and its output endpoint exists, the system SHALL keep an output stream to it open, producing silence when nothing is pending.

#### Scenario: Nothing to play
- **WHEN** no translated audio is pending
- **THEN** silence is produced and the output stream stays open

### Requirement: Output recovery
When the output stream fails or its endpoint disappears, the system SHALL report `output unavailable`, retry every second, and resume within 1 second after the endpoint is available again, keeping pending audio within the output capacity.

#### Scenario: Output endpoint disappears and returns
- **WHEN** the output endpoint is removed for 10 seconds and recreated
- **THEN** an `output unavailable` event is emitted, nothing is played to any other endpoint meanwhile, and pending audio plays within 1 second of the endpoint returning

### Requirement: Output capacity
The system SHALL hold at most 30 seconds of not yet played translated audio per direction; on overflow it SHALL drop the oldest whole turns first, then the oldest audio of the current turn, and emit a warning.

#### Scenario: Single long turn
- **WHEN** one unfinished turn grows to 40 seconds while the output is unavailable
- **THEN** its oldest 10 seconds are dropped with a warning

#### Scenario: Overflow while output is down
- **WHEN** 40 seconds of translated audio in several turns arrive while the output endpoint is unavailable
- **THEN** at most 30 seconds are kept, the oldest turns are dropped, and a warning reports the dropped duration

### Requirement: Base speed
The system SHALL play translated speech at the direction's base speed (0.5-3.0) using pitch-preserving time-stretch.

#### Scenario: Base speed 1.5 without backlog
- **GIVEN** base speed 1.5
- **WHEN** a 1-second 440 Hz tone is queued (below the catch-up threshold)
- **THEN** it plays in 0.67 s +/- 10% and its frequency stays within 2% of 440 Hz

### Requirement: Catch-up on backlog
Backlog SHALL be measured as pending playback time at base speed. When it exceeds 1 second, playback speed SHALL be base x (1 + 0.5 x (backlog - 1)), capped at the lower of 2 x base and 3.0, and SHALL return to base speed when the backlog is under 1 second. At base speed 3.0 no catch-up is possible.

#### Scenario: Burst of audio
- **GIVEN** base speed 1.0
- **WHEN** 6 seconds of translated audio arrive at once
- **THEN** they finish playing in under 5 seconds with no silent gaps between them

#### Scenario: Cap at high base speed
- **GIVEN** base speed 2.0 and a 10-second backlog
- **THEN** playback speed is 3.0

### Requirement: Start buffer
Playback of a new turn SHALL start when 150 ms of it is buffered, when the service marks the turn complete, or 300 ms after its first audio arrived, whichever happens first.

#### Scenario: Jitter between packets
- **GIVEN** base speed 1.0
- **WHEN** a 3-second turn arrives as 40 ms packets at real-time average rate, each delayed by up to 100 ms
- **THEN** the output never runs empty before the turn ends

#### Scenario: Very short turn
- **WHEN** a turn of 80 ms arrives and is marked complete
- **THEN** it plays immediately instead of waiting for 150 ms

### Requirement: Flush on stop
On direction stop or profile switch the system SHALL make the output silent within 200 ms, measured at the output endpoint's monitor for audio server quanta up to 2048 frames at 48 kHz, discarding pending translated audio including audio already handed to the audio server, and audio from the stopped run SHALL never be played afterwards.

#### Scenario: Profile switch while speaking
- **WHEN** the user switches profile while 10 seconds of translated speech are pending
- **THEN** the old output falls silent within 200 ms and none of that speech is heard later
