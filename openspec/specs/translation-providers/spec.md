# translation-providers Specification

## Purpose
Makes the translation backend configurable: which service, endpoint and model each direction uses, what it costs, and which features it supports, so new engines can be added without changing profiles, the engine API or frontends.

## Requirements

### Requirement: Provider entries in config
The system SHALL manage translation providers as config entries with a unique id, a kind (implementation type), optional session endpoint, optional REST endpoint, optional model, and per-minute prices for input and output audio. Keys SHALL belong to exactly one provider; a provider with keys SHALL NOT be deleted.

#### Scenario: Default provider
- **WHEN** the app starts and no config file exists
- **THEN** a built-in provider `gemini` of kind `gemini-live` exists with the default endpoints, model `gemini-4-live-translate`, prices $0.0053 / $0.0315 per minute, and keys `paid` and `free` belong to it

#### Scenario: Custom endpoint
- **GIVEN** provider `gemini-proxy` of kind `gemini-live` with session endpoint `wss://proxy.example/ws/...`
- **WHEN** a direction using a key of `gemini-proxy` starts
- **THEN** the session connects to that endpoint instead of the default

#### Scenario: Model override
- **WHEN** provider `gemini` sets model `gemini-5-live-translate` or `models/gemini-5-live-translate`
- **THEN** new sessions use model `models/gemini-5-live-translate` without rebuilding the app

#### Scenario: Delete provider with keys
- **WHEN** the user deletes provider `gemini-proxy` while key `p2` belongs to it
- **THEN** deletion is refused with an error listing the keys that belong to it

### Requirement: Editing a provider in use
Changing the endpoint, REST endpoint, model or options of a provider used by the running profile SHALL restart that profile like editing the profile itself. Price changes SHALL apply without restart; cost estimates are always computed from the current prices over the run's totals.

#### Scenario: Model changed while running
- **WHEN** the user changes the model of provider `gemini` while profile `video` runs with a `gemini` key
- **THEN** `video` restarts and new sessions use the new model

#### Scenario: Endpoint changed while running
- **WHEN** the user changes the session endpoint of the provider used by the running profile
- **THEN** the profile stops and reports that its keys need approval for the new endpoint

#### Scenario: Price changed while running
- **WHEN** the user changes the output price of `gemini` during a run
- **THEN** the run continues and the next usage update shows the estimate recomputed with the new price

### Requirement: Provider kinds
The system SHALL support a fixed set of provider kinds compiled into the app; this change ships kind `gemini-live`. A config entry with an unknown kind SHALL be reported as unavailable, its profiles SHALL NOT start, and the rest of the config SHALL stay usable.

#### Scenario: Unknown kind
- **WHEN** the config contains provider `x` with kind `foo-live`
- **THEN** listing providers shows `x` as unavailable with "unknown provider kind", and starting a profile that uses a key of `x` fails with that error

### Requirement: Endpoint safety
A session endpoint SHALL use `wss://` and a REST endpoint `https://`; `ws://` and `http://` SHALL be accepted only when the host is `localhost`, `127.0.0.1` or `::1`. Keys SHALL be sent only to the configured endpoints of their own provider, and authenticated requests SHALL NOT follow redirects.

#### Scenario: Plain-text remote endpoint
- **WHEN** the user sets session endpoint `ws://192.168.1.10:8080/ws`
- **THEN** validation fails because API keys would be sent unencrypted

#### Scenario: Local test server
- **WHEN** the user sets session endpoint `ws://127.0.0.1:9000/ws`
- **THEN** it is accepted, and connections to it bypass any configured proxy

#### Scenario: Custom session endpoint without REST endpoint
- **GIVEN** provider `gemini-proxy` with a custom session endpoint and no REST endpoint
- **WHEN** voices are requested for it
- **THEN** the request fails as unsupported for this provider and nothing is sent to the default Google endpoint

### Requirement: Provider capabilities
Each provider kind SHALL declare its capabilities: speech output (yes / transcripts only), voice selection, per-speaker voice replication, echo of speech already in the target language, source-language auto-detection, explicit source-language selection, and its target languages (a fixed list or "any code").

#### Scenario: Gemini capabilities
- **WHEN** capabilities of a `gemini-live` provider are requested
- **THEN** it reports speech output, voice selection, per-speaker voice replication, echo and auto-detection as supported, explicit source-language selection as unsupported, and the fixed list of documented target languages

#### Scenario: Frontend hides unsupported options
- **GIVEN** a provider kind without voice selection
- **WHEN** a frontend shows a direction using it
- **THEN** the voice option is absent or disabled, based on the declared capabilities

### Requirement: Directions validated against capabilities
Profile validation SHALL reject a direction that sets an option its provider does not support (voice, echo, source language, output or speed on a transcript-only provider), omits a source language its provider requires, or uses a target language outside the provider's fixed list.

#### Scenario: Voice on provider without voices
- **WHEN** a direction sets voice `Kore` and its key's provider does not support voice selection
- **THEN** save fails with an error naming the direction, the option and the provider

#### Scenario: Unsupported target language
- **WHEN** a `gemini-live` direction targets `xx`
- **THEN** save fails with an error that `xx` is not supported by the provider

### Requirement: Provider-specific operations
Key verification, voice listing and language listing SHALL be performed by the provider of the key or direction, so each kind uses its own API.

#### Scenario: Verify keys of two providers
- **GIVEN** key `paid` of provider `gemini` and key `p2` of provider `gemini-proxy`
- **WHEN** keys are verified
- **THEN** each key is checked against its own provider's endpoint

### Requirement: Transcript-only providers
When the provider has no speech output, the direction SHALL run without an output stream and SHALL deliver translated text only as transcript events.

#### Scenario: Subtitles-only provider
- **GIVEN** a direction whose provider reports no speech output
- **WHEN** the profile runs
- **THEN** no playback stream is opened and translated text arrives as `said` transcript events
