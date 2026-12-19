## REMOVED Requirements

### Requirement: Fatal errors stop the profile
**Reason**: a fatal error now stops only its direction.
**Migration**: see "Fatal errors stop the direction" and "Run end" in `engine-api`.

## ADDED Requirements

### Requirement: Fatal errors stop the direction
When the service rejects the API key, denies permission, or rejects the session configuration (for example unknown model), the system SHALL stop that direction without retrying, discard its pending translated audio, and report an error naming the direction id and key, never the key value. Other directions SHALL keep running. A direction stopped this way SHALL start again when it is changed or disabled and enabled.

#### Scenario: Invalid key on one row
- **GIVEN** a running profile whose direction `tv` uses an invalid key and `call_in` a valid one
- **WHEN** the first speech on `tv` makes the service reject the key
- **THEN** `tv` stops with an error naming `tv` and its key, no reconnect occurs, and `call_in` keeps translating

#### Scenario: Retry after fixing the key
- **GIVEN** `tv` stopped because its key was rejected
- **WHEN** the user stores a new value for that key
- **THEN** `tv` starts again
