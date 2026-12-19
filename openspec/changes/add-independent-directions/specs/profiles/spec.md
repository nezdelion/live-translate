## MODIFIED Requirements

### Requirement: Profile structure
A profile SHALL have a unique name and any number of directions, none included. Each direction SHALL have an `id` (1-64 characters without control characters, unique in the profile), an input endpoint, a target language code and a key name, plus optional: `enabled` (default on), source language, output endpoint (default system output), echo (default off), voice (default: the provider's default, for `gemini-live` per-speaker voice replication), base speed 0.5-3.0 (default 1.0), gate threshold -90 to 0 dBFS (default -50), idle close 10-110 s (default 90). A disabled direction SHALL be kept in the profile and SHALL NOT run.

#### Scenario: Minimal profile
- **WHEN** the user saves profile `video` with one direction: id `tv`, input `video_in`, target `ru`, key `free`
- **THEN** the profile is stored, the direction is enabled and the omitted options take their defaults

#### Scenario: Duplex profile
- **WHEN** the user saves profile `call` with direction `call_out` (mic to `en`, output `translated`) and direction `call_in` (`call_in` to `ru`, default output)
- **THEN** both directions are stored and run together when the profile starts

#### Scenario: Call and TV in one profile
- **WHEN** the user saves profile `home` with directions `call_out` (mic to `en`, output `lt_speak`), `call_in` (`lt_listen` to `ru`, headphones) and `tv` (`lt_tv` to `ru`, HDMI output)
- **THEN** all three are stored and run together when the profile starts

#### Scenario: Disabled direction
- **GIVEN** profile `home` with direction `tv` disabled
- **WHEN** the profile starts
- **THEN** `call_out` and `call_in` run, `tv` does not, and status shows `tv` as `off`

### Requirement: Direction key names
A direction SHALL use only the keys `id`, `enabled`, `input`, `source_language`, `target_language`, `key`, `output`, `echo_target_language`, `voice`, `playback_speed`, `silence_threshold_db` and `close_after_silence_s`; any other key SHALL fail loading as an unknown field naming file and line, and a missing `id` SHALL fail loading naming file and line.

#### Scenario: Minimal direction
- **WHEN** the config file has profile `video` with one direction `id = "tv"`, `input = "video_in"`, `target_language = "ru"`, `key = "free"`
- **THEN** it loads, and the direction has the defaults `enabled` on, `playback_speed` 1.0, `silence_threshold_db` -50, `close_after_silence_s` 90 and `echo_target_language` off

#### Scenario: Earlier direction key
- **WHEN** a direction in the config file still sets `gate_db = -45.0`
- **THEN** loading fails with an unknown-field error naming `gate_db`, the file path and the line, and the file is not changed

#### Scenario: Direction without id
- **WHEN** a direction in the config file has no `id`
- **THEN** loading fails naming the missing `id`, the file path and the line, and the file is not changed

### Requirement: Profile validation
The system SHALL reject a profile on save when: name empty or duplicate, a direction id invalid or used twice in the profile, empty target language, unknown key, a number not finite or outside its range (prices must be >= 0), or a direction sets an option its provider does not support. Errors SHALL name the direction by its id.

#### Scenario: Unknown key
- **WHEN** direction `tv` references key `work` that is not defined
- **THEN** save fails with an error naming direction `tv` and the missing key

#### Scenario: Not-a-number value
- **WHEN** the config file sets `playback_speed = nan`
- **THEN** validation fails naming the field

#### Scenario: Duplicate direction id
- **WHEN** profile `home` has two directions with id `tv`
- **THEN** save fails with an error naming profile `home` and id `tv`

#### Scenario: Empty profile
- **WHEN** the user saves profile `home` without directions
- **THEN** it is stored

### Requirement: Source validation
The system SHALL reject a profile on save when two enabled directions use the same input, an input names a sink monitor (`<sink>.monitor`; a sink is used as an input by its own name), or an enabled direction would capture its own or another enabled direction's translated output (directly or via a virtual microphone). Disabled directions SHALL be ignored by these checks.

#### Scenario: Same source twice
- **WHEN** enabled directions `tv_ru` and `tv_en` both use input `video_in`
- **THEN** save fails with an error that an input can feed only one direction

#### Scenario: Alternative directions on one input
- **WHEN** directions `tv_ru` and `tv_en` both use input `video_in` and `tv_en` is disabled
- **THEN** the profile is stored

#### Scenario: Enabling the alternative
- **GIVEN** the profile above
- **WHEN** the user enables `tv_en` without disabling `tv_ru`
- **THEN** the change is refused with the same-input error and nothing changes

#### Scenario: Sink monitor as source
- **WHEN** direction `tv` uses input `video_in.monitor`
- **THEN** save fails with an error naming direction `tv` and telling to use sink `video_in`

#### Scenario: Feedback loop through a virtual microphone
- **WHEN** enabled direction `call_out` outputs to microphone `translated` and enabled direction `echo` uses input `translated`
- **THEN** save fails with an error describing the loop

### Requirement: Editing a running profile
Saving changes to the running profile SHALL store them and apply them per direction, matched by id: a direction whose settings, key entry and provider connection are unchanged SHALL keep running without interruption (price changes only recompute cost); a changed direction SHALL restart; a removed or disabled direction SHALL stop; an added or enabled direction SHALL start. If a direction fails to start or restart, the new settings SHALL stay saved, that direction SHALL report an error, and the other directions SHALL keep running.

#### Scenario: Language change of one row
- **GIVEN** profile `home` runs `call_out`, `call_in` and `tv`
- **WHEN** the user changes the target language of `tv`
- **THEN** only `tv` restarts; `call_out` and `call_in` keep their sessions and their audio is not interrupted

#### Scenario: Switching a row off and on
- **GIVEN** profile `home` runs `call_out` and `tv`
- **WHEN** the user disables `call_out`
- **THEN** `call_out` stops sending at once, its pending translated audio is discarded, its state is `off`, and `tv` keeps running; enabling it again starts it

#### Scenario: Key change
- **GIVEN** `call_out` uses key `paid` and `tv` uses key `free`
- **WHEN** the user replaces the value of key `free`
- **THEN** only `tv` restarts

#### Scenario: Restart fails
- **WHEN** the user changes `tv` to use a missing non-managed input
- **THEN** the change is saved, `tv` reports an error naming the missing endpoint, and the other directions keep running
