# profiles Specification

## Purpose
Stores the user's managed devices, translation providers, key references and translation profiles in one config file, so any frontend can list, edit and switch profiles.

## Requirements

### Requirement: Config file location and format
The system SHALL store configuration in a human-editable TOML file in the platform's standard per-user config directory (on Linux `$XDG_CONFIG_HOME/live-translate/config.toml`, default `~/.config/live-translate/config.toml`). The file SHALL NOT contain key values.

#### Scenario: First start
- **WHEN** the app starts and no config file exists
- **THEN** it uses defaults (no devices, no profiles, provider `gemini` with keys `paid` and `free`) and creates the file on the first change; after that these entries are ordinary config entries that the user may edit or remove, and they are never re-added automatically

#### Scenario: Corrupt file
- **WHEN** the config file cannot be parsed or fails validation on load
- **THEN** the app reports the error with file path and line, never overwrites the file, and refuses changes until the user fixes it or applies a valid replacement draft

### Requirement: Durable, concurrent-safe saves
Every change SHALL be validated as a whole config, then written atomically (temporary file, flush, rename, directory sync), with changes from different processes serialized so that no process overwrites another's newer change.

#### Scenario: Two processes change config
- **WHEN** the CLI adds a device while the tray app saves a profile
- **THEN** the file afterwards contains both changes

#### Scenario: Crash during save
- **WHEN** the process is killed during a save
- **THEN** the file contains either the complete old or the complete new config

### Requirement: Profile structure
A profile SHALL have a unique name and one or two directions. Each direction SHALL have a source endpoint, a target language code and a key name, plus optional: source language, output endpoint (default system output), echo (default off), voice (default: the provider's default, for `gemini-live` per-speaker voice replication), base speed 0.5-3.0 (default 1.0), gate threshold -90 to 0 dBFS (default -50), idle close 10-110 s (default 90).

#### Scenario: Minimal profile
- **WHEN** the user saves profile `video` with one direction: source `video_in`, target `ru`, key `free`
- **THEN** the profile is stored and the omitted options take their defaults

#### Scenario: Duplex profile
- **WHEN** the user saves profile `call` with direction A (mic to `en`, output `translated`) and direction B (`call_in` to `ru`, default output)
- **THEN** both directions are stored and run together when the profile starts

### Requirement: Profile validation
The system SHALL reject a profile on save when: name empty or duplicate, zero or more than two directions, empty target language, unknown key, a number not finite or outside its range (prices must be >= 0), or a direction sets an option its provider does not support.

#### Scenario: Unknown key
- **WHEN** a direction references key `work` that is not defined
- **THEN** save fails with an error naming the direction and the missing key

#### Scenario: Not-a-number value
- **WHEN** the config file sets `speed = nan`
- **THEN** validation fails naming the field

### Requirement: Source validation
The system SHALL reject a profile on save when both directions use the same source, a source names a sink monitor (`<sink>.monitor`; a sink is used as a source by its own name), or a direction would capture its own or the other direction's translated output (directly or via a virtual microphone).

#### Scenario: Same source twice
- **WHEN** both directions use source `video_in`
- **THEN** save fails with an error that a source can feed only one direction

#### Scenario: Sink monitor as source
- **WHEN** a direction uses source `video_in.monitor`
- **THEN** save fails with an error naming the direction and telling to use sink `video_in`

#### Scenario: Feedback loop through a virtual microphone
- **WHEN** direction A outputs to microphone `translated` and direction B uses source `translated`
- **THEN** save fails with an error describing the loop

### Requirement: Profile create, update, rename, delete
The system SHALL provide distinct create (fails if the name exists), update (fails if missing), rename, duplicate and delete operations. Rename and delete SHALL update the remembered last profile accordingly. Deleting an unknown profile SHALL fail, unless `--if-exists` is given (exit 0).

#### Scenario: Delete running profile
- **WHEN** the user deletes the profile that is currently running
- **THEN** the system stops it first, then deletes it, and clears it as last profile

#### Scenario: Rename running profile
- **WHEN** the user renames running profile `video` to `movies`
- **THEN** the run continues under the new name and the last profile becomes `movies`

### Requirement: Editing a running profile
Saving changes to the running profile SHALL store them and restart the profile with the new settings; if the restart fails, the new settings SHALL stay saved, the run SHALL be stopped and an error reported.

#### Scenario: Restart fails
- **WHEN** the user changes the running profile to use a missing non-managed source
- **THEN** the change is saved, the profile stops, and an error names the missing endpoint

### Requirement: Whole-config drafts
The system SHALL export the current config as a draft and apply an edited draft as one validated, atomic change subject to the same rules as individual commands; a draft based on an older revision SHALL be rejected without changes. Devices SHALL NOT change through drafts. A draft SHALL be able to replace a file that does not parse.

#### Scenario: Invalid draft
- **WHEN** a draft with an invalid provider and an invalid profile is applied
- **THEN** nothing changes and all validation errors are returned

#### Scenario: Repair corrupt file
- **GIVEN** the config file does not parse
- **WHEN** the user applies a valid draft based on that file's revision
- **THEN** the file is replaced and the app works again

#### Scenario: Draft changes devices
- **WHEN** a draft adds or removes a device
- **THEN** it is rejected with a hint to use the device commands

#### Scenario: Stale draft
- **WHEN** a draft is applied after another process changed the config
- **THEN** it is rejected with a "config changed meanwhile" error

### Requirement: Last profile and auto-start
The system SHALL remember the last named profile that started successfully (ad-hoc runs do not count). Long-running frontends MAY start it automatically when auto-start is on; one-shot commands SHALL never auto-start. Starting the last profile when none is set or it no longer exists SHALL fail with a "no default profile" error.

#### Scenario: App restart with auto-start off
- **GIVEN** profile `video` was last started and auto-start is off
- **WHEN** the tray app starts
- **THEN** `video` is preselected and nothing is translated until the user starts it

#### Scenario: One-shot command with auto-start on
- **GIVEN** auto-start is on
- **WHEN** the user runs `lt devices list`
- **THEN** no profile starts

### Requirement: Supported language and voice lists
The system SHALL provide per provider the list of target languages and, per language, the voices available, for frontends to offer as choices. Voice lookup SHALL use the given key (refused if it belongs to another provider) or the first usable key of that provider, match voices by primary language subtag (`ru` matches `ru-RU`), and cache results per provider configuration and language for 24 hours; editing the provider SHALL invalidate its cache.

#### Scenario: Voices offline
- **WHEN** the voice list is requested and the API is unreachable
- **THEN** the cached list for that provider configuration and language is returned, or an empty list with an error if none is cached

#### Scenario: No key for provider
- **WHEN** voices are requested for a provider that has no usable key
- **THEN** an error says that a key of that provider is required
