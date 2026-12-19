## MODIFIED Requirements

### Requirement: Create virtual input sink
The system SHALL create a virtual sink named by the managed id. Audio that applications play into it SHALL be capturable as a translation source and SHALL NOT be audible on the speakers, except through the device's passthrough when one is configured.

#### Scenario: Sink created
- **WHEN** the user creates a virtual input sink `video_in` with description `Video-In`
- **THEN** a sink `video_in` described `Video-In` appears in the device list as managed device `video_in`

#### Scenario: No passthrough
- **GIVEN** speaker `video_in` without passthrough
- **WHEN** a player plays into it
- **THEN** nothing is heard on any physical output
