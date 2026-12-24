## ADDED Requirements

### Requirement: Setup of a named profile
The setup operation SHALL take the name of the profile to create or update; `lt setup` SHALL use `main`. All profiles set up this way SHALL share `lt_listen` and `lt_speak`.

#### Scenario: Second profile
- **GIVEN** `main` was set up
- **WHEN** a frontend sets up `work`
- **THEN** `work` has its own `listen`, `main` is unchanged, and no second pair of devices is created

### Requirement: Setup keeps the key of speak
The setup operation SHALL give the chosen key to `listen`. An existing `speak` SHALL keep its key unless it used the same key as `listen` before or its key has no value.

#### Scenario: Different tiers
- **GIVEN** `listen` uses `paid` and `speak` uses `free`, both with values
- **WHEN** the user runs `lt setup` again and changes nothing
- **THEN** `speak` still uses `free`

### Requirement: Setup choice of untranslated voice
The setup operation SHALL accept whether `lt_speak` has passthrough and create or change the device accordingly; without this choice it SHALL be on for a new device and unchanged for an existing one.

#### Scenario: Declined on creation
- **WHEN** a frontend sets up speech with passthrough declined
- **THEN** `lt_speak` is created without passthrough
