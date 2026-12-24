# Spec Delta

## ADDED Requirements

### Requirement: Application rows
The caption of a row from an application device SHALL be the name of the application. Its original volume, removal and move with the output SHALL work as for a row from an LT speaker, and removing the last row of an application SHALL remove its device. Where virtual devices are not supported, "Add translation" SHALL offer applications and not the user's voice.

#### Scenario: Add an application
- **GIVEN** `main` translates Chrome on macOS and runs
- **WHEN** the user adds Zoom in "Add translation"
- **THEN** row "Zoom" runs and the row of Chrome was not interrupted

### Requirement: Application row hints
When its application is not running or plays nothing, the row SHALL say so with the name of the application, and not to pick an output in the player. When the recording of system audio is not allowed, it SHALL say so with an action that opens the page of System Settings.

#### Scenario: Application closed
- **WHEN** the application of a row is closed during a run
- **THEN** the row says to open it, and no other row changes

#### Scenario: Permission withdrawn
- **WHEN** the row starts without the permission
- **THEN** it shows the hint and the action, and says that the original is playing
