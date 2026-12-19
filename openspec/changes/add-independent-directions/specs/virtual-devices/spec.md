## MODIFIED Requirements

### Requirement: Ensure devices for a profile
Before starting a direction (at run start or during a run) the system SHALL check the endpoints that direction references, and only if none is a missing non-managed endpoint or a managed name occupied by a foreign device, SHALL create its missing managed devices from their stored definitions. A direction failing this check SHALL report the endpoint and not start; other directions SHALL be checked and started on their own. Disabled directions SHALL NOT be checked.

#### Scenario: Missing device recreated on start
- **GIVEN** profile `video` uses managed sink `video_in` which currently does not exist
- **WHEN** profile `video` is started
- **THEN** `video_in` is created before capture begins

#### Scenario: Missing foreign device
- **GIVEN** a profile's only direction references a missing non-managed endpoint and a missing managed device
- **WHEN** the profile is started
- **THEN** start fails with an error naming the missing endpoint and nothing is created

#### Scenario: Mixed start
- **GIVEN** direction `tv` references a missing non-managed output, and direction `call_in` references missing managed speaker `lt_listen`
- **WHEN** the profile is started
- **THEN** `lt_listen` is created and `call_in` runs, and `tv` reports the missing endpoint
