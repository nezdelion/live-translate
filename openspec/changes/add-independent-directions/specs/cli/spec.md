## ADDED Requirements

### Requirement: Direction switch commands
The CLI SHALL provide `lt profiles enable <profile> <id>` and `lt profiles disable <profile> <id>`, which call `set_direction_enabled`. An unknown profile or id SHALL exit 1 naming it; a profile running in another process SHALL exit 3.

#### Scenario: Disable a row
- **WHEN** the user runs `lt profiles disable home tv`
- **THEN** direction `tv` of `home` is stored disabled and the command exits 0

#### Scenario: Profile running in another process
- **GIVEN** the tray runs profile `home`
- **WHEN** the user runs `lt profiles enable home tv`
- **THEN** the command exits 3 naming profile `home` and the owning process

## MODIFIED Requirements

### Requirement: Run command
The CLI SHALL provide `lt run [<profile>]` that starts the profile (default: last profile), prints state changes and transcripts with timestamps and direction ids, and on Ctrl+C stops gracefully and prints the usage summary. The exit code SHALL be 1 when the run's final usage lists a direction that ended with a fatal error, otherwise 0 after Ctrl+C. The CLI SHALL never auto-start a profile in other commands.

#### Scenario: Run and stop
- **WHEN** the user runs `lt run video`, speaks, then presses Ctrl+C
- **THEN** transcripts are printed as `[HH:MM:SS] tv heard: ...` / `tv said: ...`, and on Ctrl+C a usage summary per direction id is printed and the exit code is 0

#### Scenario: Fatal error
- **WHEN** the only running direction stops because of an invalid key
- **THEN** the CLI prints the error and the usage summary and exits 1

#### Scenario: One direction fails
- **GIVEN** `lt run home` runs `call_out` and `tv`
- **WHEN** `tv` stops because of an invalid key and the user later presses Ctrl+C
- **THEN** the CLI printed the error for `tv` when it happened, `call_out` translated until Ctrl+C, and the exit code is 1

#### Scenario: No default profile
- **WHEN** the user runs `lt run` and no last profile exists
- **THEN** the CLI prints "no default profile" with the list of profiles and exits 2
