## ADDED Requirements

### Requirement: Check one key
The engine SHALL verify a single named key with its provider (`check_key(name)`), with the same result kinds as the check of all keys and the warnings that concern this key (same value as a key of another tier, environment fallback in use). Other keys SHALL NOT be verified with their providers. An unknown name SHALL be reported as not found before anything else.

#### Scenario: Freshly added key
- **WHEN** the UI checks key `paid` right after adding it
- **THEN** only `paid` is verified with its provider and the result names it

#### Scenario: Shared value
- **GIVEN** keys `paid` and `free` resolve to the same value
- **WHEN** `paid` is checked
- **THEN** the result carries the shared-value warning, and `free` is not verified

#### Scenario: Unknown key
- **WHEN** key `nope` is checked
- **THEN** it is reported as not found, without any connection
