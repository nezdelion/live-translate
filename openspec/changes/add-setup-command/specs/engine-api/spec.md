## ADDED Requirements

### Requirement: Setup operation
The engine SHALL provide one operation that takes a key name, my language, an output sink and, optionally, the other side's language with a microphone source, and makes profile `main`: persistent virtual speaker `lt_listen` ("LT · App sound"), direction `listen` from it to my language into the output, and, when speech is given, persistent virtual microphone `lt_speak` ("LT · Translated mic") and direction `speak` from the microphone to the other side's language into `lt_speak`.

#### Scenario: Call
- **GIVEN** an empty config with key `free`
- **WHEN** a frontend sets up key `free`, my language `ru`, output `headset`, their language `en` and microphone `mic`
- **THEN** both devices exist and are persistent, `main` has enabled `listen` and `speak` with these fields, `language` is `ru` and starting the last profile starts `main`

#### Scenario: Listening only
- **WHEN** a frontend sets up without the other side's language
- **THEN** no `lt_speak` and no `speak` are created

### Requirement: Setup defaults
The setup operation SHALL save my language as `language` and `main` as the last profile.

#### Scenario: Start after setup
- **GIVEN** profile `video` was the last profile
- **WHEN** the setup runs and the last profile is started
- **THEN** `main` starts

### Requirement: Setup passthrough
The setup SHALL create devices with passthrough on: `lt_listen` to the output, `lt_speak` from the microphone, with the default original volumes. On an existing device it SHALL update the target only when passthrough is on. The other options of an existing device, including persistence, SHALL stay.

#### Scenario: Passthrough turned off by the user
- **GIVEN** the user turned passthrough of `lt_speak` off after a setup
- **WHEN** the setup runs again
- **THEN** passthrough of `lt_speak` stays off

### Requirement: Repeated setup
Running the setup again SHALL update the objects it owns from the new answers, keep their other options, and leave every other device, key, profile and direction unchanged. Without speech an existing `speak` SHALL be disabled, not removed. When profile `main` runs in another process, the operation SHALL fail with the run-elsewhere error.

#### Scenario: Other directions kept
- **GIVEN** `main` has `listen` with playback speed 1.2 and the user's own direction `tv`
- **WHEN** the setup runs again with my language `de`
- **THEN** `listen` has target `de` and speed 1.2, and `tv` is unchanged

#### Scenario: Speech no longer translated
- **GIVEN** `main` has `listen` and `speak`
- **WHEN** the setup runs again without speech
- **THEN** `speak` is disabled and `lt_speak` still exists
