## MODIFIED Requirements

### Requirement: Editing a provider in use
Changing the endpoint, REST endpoint, model or options of a provider used by the running profile SHALL restart only the directions whose key uses that provider, like editing those directions. Price changes SHALL apply without restart; cost estimates are computed from the current prices over the usage a direction records with that provider since its last key or provider change; earlier usage keeps the prices in effect at that change.

#### Scenario: Model changed while running
- **WHEN** the user changes the model of provider `gemini` while profile `video` runs with a `gemini` key
- **THEN** the directions using `gemini` restart and new sessions use the new model

#### Scenario: Two providers in one profile
- **GIVEN** `call_out` uses a key of provider `gemini` and `tv` a key of provider `gemini_eu`
- **WHEN** the user changes the model of `gemini_eu`
- **THEN** only `tv` restarts

#### Scenario: Endpoint changed while running
- **WHEN** the user changes the session endpoint of the provider used by the running profile
- **THEN** the directions using it stop and report that their keys need approval for the new endpoint, and other directions keep running

#### Scenario: Price changed while running
- **WHEN** the user changes the output price of `gemini` during a run
- **THEN** the run continues and the next usage update shows the estimate recomputed with the new price
