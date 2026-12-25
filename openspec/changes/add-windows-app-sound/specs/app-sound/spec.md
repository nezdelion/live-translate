# Spec Delta

## MODIFIED Requirements

### Requirement: Original of an application
With `passthrough` set, the original SHALL be heard at `original_volume` while a direction from the application translates: on macOS in the `passthrough` device and not on the output of the application, on Windows on the output of the application. The original volume SHALL be relative to the volume the application had before. Otherwise, also when translation is lost or stopped, the application SHALL play by itself at the volume it had before. Without `passthrough` the original SHALL never be changed. The level of the original SHALL NOT change what is sent to translation.

#### Scenario: Quiet original
- **GIVEN** an application device on macOS with `original_volume = 0.15` and `passthrough` into headphones
- **WHEN** the direction translates
- **THEN** the original is heard in the headphones at 15% under the translation

#### Scenario: Quiet original on Windows
- **GIVEN** an application at 80% in the Windows mixer and `original_volume = 0.15`
- **WHEN** the direction translates
- **THEN** the application is at 12% in the mixer, and at 80% again after the run

#### Scenario: Two sounds of one application
- **GIVEN** an application on Windows with two entries in the mixer, at 80% and 40%, and `original_volume = 0.15`
- **WHEN** the direction translates
- **THEN** they are at 12% and 6%, and at 80% and 40% again after the run

#### Scenario: Original at zero
- **GIVEN** `original_volume = 0`
- **WHEN** the application plays speech
- **THEN** the original is not heard and the speech is translated

#### Scenario: Translation lost
- **WHEN** the provider stops answering while the application plays speech
- **THEN** the application is heard at the volume it had before, and is quiet again when translation returns

#### Scenario: Headphones absent
- **WHEN** the `passthrough` device disappears during a run
- **THEN** the application is not left silent

## ADDED Requirements

### Requirement: Volume of an application after a failure
When the app is killed, the volume of the application SHALL be back within 2 s. When this could not happen, for example after a power loss, the next start of the app or of `lt run` SHALL put it back, at the latest when the application plays again. When this protection cannot be set up, the original SHALL stay at full volume with a warning, and the translation SHALL go on. A volume the user has changed since SHALL NOT be touched.

#### Scenario: Killed during translation
- **GIVEN** an application is turned down to 12% from 80%
- **WHEN** the app is ended in the Task Manager
- **THEN** the application is at 80% within 2 s

#### Scenario: Power loss
- **GIVEN** the computer turned off during translation
- **WHEN** the app starts next time
- **THEN** the application is at 80% as soon as it runs, and nothing had to be done by the user

#### Scenario: Application restarted while turned down
- **GIVEN** an application is turned down to 12% from 80%
- **WHEN** it is closed and opened again during the run
- **THEN** it is at 12%, not lower, and at 80% after the run

### Requirement: Applications on Windows
Applications SHALL be supported wherever Windows gives the sound of a process, without a request for permission. Where it does not, applications SHALL NOT be offered and a direction from an application device SHALL fail saying that Windows 11 is needed.

#### Scenario: Browser with helpers
- **WHEN** a video plays in a browser whose sound comes from a helper process
- **THEN** the browser is in the list once, and its sound is translated

#### Scenario: Old Windows 10
- **WHEN** a config with an application device is used where the capture does not exist
- **THEN** its direction fails with the reason and other directions run
