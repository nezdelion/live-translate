# api-keys Specification

## Purpose
Manages the API keys of translation providers, keeping key values secret while letting profiles choose which key (and so which provider and billing tier) each direction uses.

## Requirements

### Requirement: Named keys with provider and billing tier
The system SHALL manage API keys as named entries, each with a unique name, the provider it belongs to and a billing tier of `paid` or `free`. Profiles SHALL reference keys by name only; a direction's provider is the provider of its key.

#### Scenario: Key added
- **WHEN** the user adds key `work` for provider `gemini` with tier `paid` and a value
- **THEN** key `work` is listed with provider `gemini` and tier `paid`, and the value is stored in the secret store

#### Scenario: Unknown provider
- **WHEN** the user adds a key for a provider id that does not exist
- **THEN** the system rejects it with an error naming the provider

#### Scenario: Duplicate name
- **WHEN** the user adds a key whose name already exists without asking to replace
- **THEN** the system rejects it and nothing changes

### Requirement: Replace and remove keys
Replacing SHALL change only the stored value. Removing SHALL be refused while any profile references the key (listing those profiles); otherwise the key SHALL stop resolving immediately and its stored value SHALL be deleted. A removed or replaced value SHALL never be resolved again, even if a later deletion of it failed or the process was interrupted. Removing an unknown key SHALL fail, unless `--if-exists` is given (exit 0).

#### Scenario: Remove referenced key
- **WHEN** the user removes key `free` used by profile `video`
- **THEN** removal is refused with an error naming `video`

#### Scenario: Secret store delete fails
- **WHEN** deleting the stored value fails during removal
- **THEN** the key is removed from the list with a warning, and re-adding a key with the same name never yields the old value

#### Scenario: Names cannot alias
- **GIVEN** provider `a/b` with key `c` and provider `a` with key `b/c`
- **WHEN** both keys are stored
- **THEN** each resolves to its own value

#### Scenario: Re-add under another provider
- **GIVEN** key `p2` of provider `gemini` was removed
- **WHEN** `p2` is added again for provider `gemini-proxy` without a value in the secret store or environment
- **THEN** the key has no value, and the old value is not sent anywhere

### Requirement: Secure key storage
The system SHALL store key values in the operating system's secret store, scoped by provider and key name, and SHALL NOT write them to the config file, logs, events, errors, or command output. A change that writes both the secret store and the config SHALL leave no orphaned secret on failure.

#### Scenario: Secret store unavailable
- **WHEN** the secret store is unavailable or locked while adding a key
- **THEN** the system fails with an error suggesting the environment-variable fallback and stores nothing in plain text

### Requirement: Key value never disclosed
User-facing output about keys SHALL be limited to name, provider, tier, origin, length, verification status and a reason text from which every occurrence of the key value has been removed.

#### Scenario: Echoed secret
- **WHEN** a provider's error reason contains the key value
- **THEN** the reported reason shows `[redacted]` in its place, in output, events and logs

### Requirement: Environment variable fallback
A key value SHALL be taken from the secret store when present, otherwise from the key's environment variable when that is set and non-empty; when the secret store is unavailable or locked, the environment value SHALL be used with a warning. Each key MAY name its environment variable; defaults map `GEMINI_API_KEY` to key `paid` (tier paid) and `GEMINI_API_KEY_FREE` to key `free` (tier free), both of provider `gemini`.

#### Scenario: Env fallback used
- **GIVEN** no stored value for key `free` and `GEMINI_API_KEY_FREE` set in the environment
- **WHEN** a direction using key `free` starts
- **THEN** the environment value is used and key listing reports origin `env:GEMINI_API_KEY_FREE`

#### Scenario: Key missing everywhere
- **WHEN** a direction starts with a key that has no stored value and no non-empty environment value
- **THEN** start fails with an error naming the key and how to provide it

### Requirement: Key approved for its provider's endpoints
A key SHALL be usable only with the exact endpoints its provider had when the key was added or last approved through the approve command; after any change of the provider's session or REST endpoint, the key SHALL be refused until approved again. This SHALL apply to stored and environment values.

#### Scenario: Provider endpoint changed to a proxy
- **GIVEN** key `paid` added while provider `gemini` used Google's endpoints
- **WHEN** the user changes `gemini`'s session endpoint to `wss://proxy.example/ws` and starts a profile using `paid`
- **THEN** start fails with "key `paid` is not approved for proxy.example" and nothing is sent to the proxy until the user approves the key

### Requirement: Key bindings kept outside the config file
Approvals and the link between a key and its stored value SHALL be kept outside the config file, so neither config edits nor drafts can grant approval, and repairing a broken config file keeps stored keys usable.

#### Scenario: Config file repaired
- **GIVEN** a config file broken by a syntax error in a profile section, and keys stored in the secret store
- **WHEN** the user repairs it with a draft that keeps key names and provider endpoints
- **THEN** the stored keys work without being entered again

#### Scenario: Save outcome uncertain
- **WHEN** saving the config after adding or replacing a key reports that the file was renamed but its directory could not be synced
- **THEN** the engine determines which config is visible, and the key referenced by it still resolves

#### Scenario: Draft tries to approve
- **WHEN** a draft or a hand edit changes a provider endpoint
- **THEN** the provider's keys stay blocked until approved with the command

### Requirement: Key verification
The system SHALL verify a key on request through its provider, using the same path a session uses (for `gemini-live`: connect and a session setup with a default target language, without sending audio), and report per key one of: valid, invalid key, permission denied, model or configuration error, quota exceeded, network or TLS error. It SHALL warn when two keys of different tiers resolve to the same value.

#### Scenario: Invalid key
- **WHEN** verification runs for a key the provider rejects
- **THEN** the result for that key is `invalid key` with the sanitized reason

#### Scenario: Same value under two tiers
- **WHEN** keys `paid` and `free` resolve to the same value
- **THEN** verification reports a warning that both use the same key

### Requirement: Free tier data-use note
Wherever keys and costs of a `free` key are shown, the system SHALL note that on the free tier the provider may use submitted data to improve its products.

#### Scenario: Listing a free key
- **WHEN** keys are listed
- **THEN** key `free` is shown with the data-use note
