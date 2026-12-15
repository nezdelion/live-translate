# translation-session Specification

## Purpose
Runs one translation direction: captures audio from a source, streams it to the direction's translation provider only while there is sound, and delivers translated speech and transcripts, while keeping billing to the minimum.

## Requirements

### Requirement: Session configuration
Each direction SHALL open its session with the provider of its key, using that provider's endpoint and model. For kind `gemini-live` the session SHALL request audio output, input and output transcription, the direction's target language and echo flag, and the configured voice when set; the source language SHALL NOT be sent (the service detects it).

#### Scenario: Preset voice
- **GIVEN** a direction with voice `Kore`
- **WHEN** a session opens
- **THEN** the session requests prebuilt voice `Kore` for all translated speech

#### Scenario: No voice set
- **WHEN** a session opens for a direction without a voice
- **THEN** no speech configuration is sent and the service's per-speaker voice replication is used

### Requirement: Audio capture format and queue
The system SHALL capture the source as 16 kHz signed 16-bit little-endian mono PCM in 100 ms chunks stamped with their capture time, and SHALL keep at most the newest 5 seconds waiting to be sent; when full, the oldest chunk SHALL be dropped without blocking capture, and any audio lost before chunking SHALL be counted in the same warning.

#### Scenario: Slow network
- **WHEN** sending is stalled for 8 seconds while capture continues
- **THEN** when sending resumes, only the newest 5 seconds of chunks are sent, in capture order, and a warning event reports how much audio was dropped

### Requirement: Capture recovery
When the capture stream fails or its endpoint disappears, the system SHALL report the direction as `source unavailable`, retry every second, and resume capture within 1 second after the endpoint is available again. Silence time SHALL keep counting during the outage.

#### Scenario: Source disappears and returns
- **WHEN** the source endpoint is removed for 20 seconds and then recreated
- **THEN** a `source unavailable` event is emitted, capture resumes within 1 second of the endpoint returning, and no other endpoint is captured meanwhile

### Requirement: Energy gate
The system SHALL classify each chunk as loud when its RMS level exceeds the direction's gate threshold (dBFS). Gate timing SHALL use capture timestamps and SHALL advance on a 100 ms clock tick even when no chunks arrive. While idle, the first session SHALL open only when a loud chunk arrives; replacement sessions follow the reconnect policy.

#### Scenario: Silence does not open a session
- **GIVEN** the source plays nothing
- **WHEN** the direction is running
- **THEN** no session is opened and nothing is billed

#### Scenario: Sound opens a session
- **WHEN** a loud chunk arrives while idle
- **THEN** a session opens and the 300 ms of audio captured before the loud chunk (pre-roll) is sent first, followed by live audio

#### Scenario: Capture stalls during a session
- **WHEN** no chunks arrive for 2 seconds during an open session
- **THEN** the gate treats the time as silence: end-of-stream is signalled after 1 second and idle close still happens on time

### Requirement: Hangover and end of utterance
While a session is open, a chunk SHALL be sent when it was captured no more than 1.0 second after the last loud chunk. After that the system SHALL stop sending and signal end of audio stream exactly once. When a loud chunk returns it SHALL send the buffered pre-roll, then resume.

#### Scenario: Pause between sentences
- **WHEN** the speaker pauses for 3 seconds and continues
- **THEN** audio after the first second of silence is not sent, end-of-stream is signalled once, and on resume the 300 ms before the new sound is sent before it

### Requirement: Idle close
The system SHALL close the session after the direction's idle-close time (10-110 s, default 90 s, always below the service's 120 s inactivity limit) of continuous silence measured from the last loud chunk, and wait for sound without a session. Reconnects SHALL NOT reset the silence clock.

#### Scenario: Video paused
- **WHEN** the source is silent for 90 seconds during an open session
- **THEN** the session is closed, an idle state event is emitted, and a new session opens when sound returns

### Requirement: Reconnect policy
When the service ends a session (GoAway, dropped connection, time limit, server inactivity close), the system SHALL reconnect immediately if a loud chunk was captured within the idle-close time, and otherwise wait for sound. A local stop SHALL always win over a pending reconnect.

#### Scenario: Server closes during silence
- **WHEN** the service closes the session and the last loud chunk was 100 seconds ago with idle close 90
- **THEN** no reconnect happens until sound returns

#### Scenario: Stop during backoff
- **WHEN** the user stops the profile while a reconnect is waiting
- **THEN** no further connection attempt is made

### Requirement: Reconnect backoff
Consecutive failed connects SHALL be retried with delays growing from 1 to 30 seconds with jitter; a session that ends within 10 s of setup other than by GoAway (dropped connection or a close by the service, clean or not) counts as a failed connect.

#### Scenario: Network outage during speech
- **WHEN** connecting fails repeatedly while the speaker talks
- **THEN** retries continue with growing delay up to 30 s and each failure is reported as a warning event

#### Scenario: Session dropped right after setup
- **WHEN** the service accepts sessions and drops each within a few seconds of setup while the speaker talks
- **THEN** each new attempt waits a growing delay and a warning is reported, instead of reconnecting in a tight loop

### Requirement: GoAway handover
On GoAway the system SHALL open a new session at once when speech is recent (per the reconnect policy) and send new audio only to it. The old session SHALL keep receiving until it closes or its remaining time (at most 5 s) runs out; audio already sent to it SHALL NOT be resent. Translated audio of the old session SHALL play before that of the new one; old audio arriving after the drain ends SHALL be dropped with a warning.

#### Scenario: GoAway during speech
- **WHEN** the service sends GoAway with 10 seconds left while the speaker talks
- **THEN** a new session opens, the translation of what was already sent plays before the new session's audio, no input is sent twice, and a reconnect event is emitted

#### Scenario: GoAway during a long pause
- **WHEN** GoAway arrives 100 seconds after the last loud chunk (idle close 90)
- **THEN** no replacement session is opened until sound returns

### Requirement: Session timeouts
Connecting plus setup acknowledgement SHALL time out after 10 seconds, a send blocked for 5 seconds SHALL be treated as a dropped connection, and closing a session SHALL take at most 2 seconds before it is abandoned.

#### Scenario: Setup never acknowledged
- **WHEN** the server accepts the connection but never acknowledges setup
- **THEN** after 10 seconds the attempt fails as a retryable error and the reconnect policy applies

### Requirement: Fatal errors stop the profile
When the service rejects the API key, denies permission, or rejects the session configuration (for example unknown model), the system SHALL stop the whole profile (all directions) without retrying, discard pending translated audio, and report a fatal outcome naming the direction and key, never the key value.

#### Scenario: Invalid key in a duplex profile
- **GIVEN** a running duplex profile whose direction B uses an invalid key
- **WHEN** the first speech on B makes the service reject the key
- **THEN** both directions stop, final usage is recorded, a fatal error event names direction B and its key, and no reconnect occurs

### Requirement: Server message handling
The system SHALL accept JSON server messages in text or binary frames, handle several fields in one message, ignore unknown fields, accept translated audio only as 24 kHz 16-bit little-endian mono PCM, and drop (with a warning) audio parts that are malformed, misaligned, of another format, or larger than 8 MiB decoded.

#### Scenario: Mixed message
- **WHEN** one server message carries translated audio, an output transcription and usage metadata
- **THEN** the audio is played, the transcript emitted and the provider usage metadata logged for diagnostics (cost uses audio counters only)

#### Scenario: Interrupted turn
- **WHEN** the service marks a turn interrupted while its audio is still queued
- **THEN** the not yet played audio of that turn is dropped

#### Scenario: Structured error message
- **WHEN** the service sends an error message rejecting the key instead of closing the connection
- **THEN** it is handled as a fatal key error, not ignored

#### Scenario: Malformed audio part
- **WHEN** an audio part has an odd byte length or invalid base64
- **THEN** that part is dropped with a warning and the session continues

### Requirement: Transcripts and turn end
The system SHALL emit recognized source text and translated text of each direction as events as they arrive, and an end-of-turn event when the service marks a translation turn complete.

#### Scenario: Transcript events
- **WHEN** the service returns input and output transcription fragments and then marks the turn complete
- **THEN** each fragment is emitted tagged with the direction and kind (heard / said), followed by an end-of-turn event for that direction

### Requirement: Usage and cost
The system SHALL count, per direction and over the whole run including reconnects, seconds of audio actually sent (including pre-roll) and seconds of translated audio received, and SHALL estimate cost as sent minutes x input price + received minutes x output price of the direction's provider for `paid` keys, and $0 for `free` keys. Costs SHALL be labelled as estimates.

#### Scenario: Usage report
- **WHEN** a direction has sent 10 minutes and received 8 minutes on a paid key of the default `gemini` provider ($0.0053 / $0.0315)
- **THEN** reported usage is sent 10.0 min, received 8.0 min, estimated cost about $0.305

#### Scenario: Free key
- **WHEN** the same usage happens on a free key
- **THEN** cost is reported as $0 with the note "free tier: the provider may use the data to improve its products"

#### Scenario: Totals across reconnects
- **WHEN** a direction reconnects twice during a run
- **THEN** usage totals include audio from all three sessions
