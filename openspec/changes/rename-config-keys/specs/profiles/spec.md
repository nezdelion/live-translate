## ADDED Requirements

### Requirement: Direction key names
A direction SHALL use only the keys `input`, `source_language`, `target_language`, `key`, `output`, `echo_target_language`, `voice`, `playback_speed`, `silence_threshold_db` and `close_after_silence_s`; any other key SHALL fail loading as an unknown field naming file and line.

#### Scenario: Minimal direction
- **WHEN** the config file has profile `video` with one direction `input = "video_in"`, `target_language = "ru"`, `key = "free"`
- **THEN** it loads, and the direction has the defaults `playback_speed` 1.0, `silence_threshold_db` -50, `close_after_silence_s` 90 and `echo_target_language` off

#### Scenario: Earlier direction key
- **WHEN** a direction in the config file still sets `gate_db = -45.0`
- **THEN** loading fails with an unknown-field error naming `gate_db`, the file path and the line, and the file is not changed

### Requirement: Provider, key and device key names
A provider SHALL use only `kind`, `session_endpoint`, `rest_endpoint`, `model`, `price_input_per_min`, `price_output_per_min`; a key entry `provider`, `tier`, `env_var`; a managed device `id`, `kind` (`speaker` or `mic`), `description`, `persist`. Anything else SHALL fail loading naming file and line.

#### Scenario: Earlier provider key
- **WHEN** a provider in the config file sets `price_in = 0.005`
- **THEN** loading fails with an unknown-field error naming `price_in`, the file path and the line

#### Scenario: Earlier device kind
- **WHEN** a device in the config file has `kind = "sink"`
- **THEN** loading fails naming the invalid value, the file path and the line

## MODIFIED Requirements

### Requirement: Profile validation
The system SHALL reject a profile on save when: name empty or duplicate, zero or more than two directions, empty target language, unknown key, a number not finite or outside its range (prices must be >= 0), or a direction sets an option its provider does not support.

#### Scenario: Unknown key
- **WHEN** a direction references key `work` that is not defined
- **THEN** save fails with an error naming the direction and the missing key

#### Scenario: Not-a-number value
- **WHEN** the config file sets `playback_speed = nan`
- **THEN** validation fails naming the field
