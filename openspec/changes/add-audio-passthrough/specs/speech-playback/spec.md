## MODIFIED Requirements

### Requirement: Flush on stop
On direction stop or profile switch the system SHALL make the translated speech on the output silent within 200 ms, measured at the output endpoint's monitor for audio server quanta up to 2048 frames at 48 kHz, discarding pending translated audio including audio already handed to the audio server, and audio from the stopped run SHALL never be played afterwards. Passthrough audio and the next profile's speech MAY play on that output.

#### Scenario: Profile switch while speaking
- **WHEN** the user switches profile while 10 seconds of translated speech are pending
- **THEN** the old run's translated speech disappears from the old output within 200 ms and none of it is heard later

#### Scenario: Stop with microphone passthrough
- **GIVEN** microphone `lt_speak` with passthrough at original volume 0.15 and the user speaking on a different pitch than the translation
- **WHEN** the run stops
- **THEN** the translation's pitch disappears from `lt_speak` within 200 ms, and the user's voice stays present and then returns to full volume
