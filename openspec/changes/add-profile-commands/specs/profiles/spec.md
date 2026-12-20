## ADDED Requirements

### Requirement: My language
The config SHALL have an optional top-level `language` (the user's own language, non-empty), part of the general settings. A new direction without a target language SHALL take it, unless its output is a virtual microphone of this app; the language is stored in the direction, so a later change of `language` leaves existing directions as they are.

#### Scenario: New listening direction takes my language
- **GIVEN** `language = "ru"`
- **WHEN** a direction is added from `video_in` to the default output without a target language
- **THEN** it is stored with target language `ru`

#### Scenario: Speaking direction needs its language
- **GIVEN** `language = "ru"` and virtual microphone `lt_speak`
- **WHEN** a direction is added with output `lt_speak` without a target language
- **THEN** it is rejected with an error that the other side's language is needed

#### Scenario: No language set
- **GIVEN** no `language` in the config
- **WHEN** a direction is added without a target language
- **THEN** it is rejected with an error telling how to set `language`

#### Scenario: Empty language
- **WHEN** the config file sets `language = ""`
- **THEN** validation fails naming `language`
