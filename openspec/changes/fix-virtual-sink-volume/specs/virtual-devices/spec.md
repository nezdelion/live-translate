## ADDED Requirements

### Requirement: Volume of virtual sinks
The volume and mute of a virtual speaker or of the playback sink of a virtual microphone SHALL NOT change what is captured from the device.

#### Scenario: Virtual speaker muted on the desktop
- **GIVEN** a player plays into virtual speaker `video_in`
- **WHEN** the user turns `video_in` down or mutes it in the volume control of the desktop
- **THEN** the translator still gets the sound at its full level

#### Scenario: Playback sink of a microphone turned down
- **WHEN** the volume of `translated_play` is set to 10%
- **THEN** applications that record from `translated` get the same level as before
