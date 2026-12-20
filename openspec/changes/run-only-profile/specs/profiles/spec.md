## MODIFIED Requirements

### Requirement: Last profile and auto-start
The system SHALL remember the last named profile that started successfully (ad-hoc runs do not count). Long-running frontends MAY start it automatically when auto-start is on; one-shot commands SHALL never auto-start. Starting the last profile when none is set or it no longer exists SHALL start the only profile when exactly one exists, and otherwise fail with a "no default profile" error.

#### Scenario: App restart with auto-start off
- **GIVEN** profile `video` was last started and auto-start is off
- **WHEN** the tray app starts
- **THEN** `video` is preselected and nothing is translated until the user starts it

#### Scenario: One-shot command with auto-start on
- **GIVEN** auto-start is on
- **WHEN** the user runs `lt devices list`
- **THEN** no profile starts

#### Scenario: Only profile never started
- **GIVEN** profile `main` is the only profile and no profile has started yet
- **WHEN** the user runs `lt run`
- **THEN** `main` starts

#### Scenario: Several profiles, none started
- **GIVEN** profiles `main` and `tv` and no profile has started yet
- **WHEN** the user runs `lt run`
- **THEN** it fails with "no default profile" listing `main` and `tv`
