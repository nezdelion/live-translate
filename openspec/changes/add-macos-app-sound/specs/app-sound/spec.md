# Spec Delta

## Purpose

Translates the sound of a chosen application without a virtual device, with the original quiet under the translation.

## ADDED Requirements

### Requirement: Applications to choose
Where the platform supports it, the system SHALL list applications whose sound can be translated, by name, those that play sound now first. Helper processes SHALL be shown as their application. The app itself and applications whose sound cannot be told apart from others SHALL NOT be listed.

#### Scenario: Video in a browser
- **WHEN** a video plays in Chrome and the user opens the list
- **THEN** "Google Chrome" is first, once, without its helpers

### Requirement: Application device
A device of kind `app` SHALL be the input of a direction and give the sound of all processes of its application, also of those started later, and of no other application. Adding it SHALL NOT change anything in the system or in the application. The translated speech SHALL NOT get into the input.

#### Scenario: Two applications
- **GIVEN** a direction from Chrome
- **WHEN** Chrome and a music player play at the same time
- **THEN** only the sound of Chrome is translated, and the player is heard as before

#### Scenario: New process
- **WHEN** Chrome starts a new process for sound during a run
- **THEN** its sound is translated without a restart of the direction

### Requirement: Application not running
When the application is not running, the direction SHALL report its source as unavailable, naming the application, and SHALL continue by itself when the application starts. The run SHALL NOT end because of this.

#### Scenario: Application restarted
- **GIVEN** a running direction from Zoom
- **WHEN** the user quits Zoom and opens it again
- **THEN** the direction reports that Zoom is not running and then translates again

### Requirement: Original of an application
With `passthrough` set, the original SHALL play at `original_volume` into that device, and nothing of it on the output of the application, while a direction from it translates. Otherwise, also when translation is lost or stopped, the application SHALL play by itself at full volume. Without `passthrough` the original SHALL never be changed.

#### Scenario: Quiet original
- **GIVEN** an application device with `original_volume = 0.15` and `passthrough` into headphones
- **WHEN** the direction translates
- **THEN** the original is heard in the headphones at 15% under the translation

#### Scenario: Translation lost
- **WHEN** the provider stops answering while the application plays speech
- **THEN** the application is heard at full volume, and is quiet again when translation returns

#### Scenario: Headphones absent
- **WHEN** the `passthrough` device disappears during a run
- **THEN** the application plays by itself and is not left silent

### Requirement: Original after exit
When the app stops translating, quits or is killed, the application SHALL be heard at full volume within 2 s without any action of the user.

#### Scenario: Killed process
- **GIVEN** the original is at 0% under the translation
- **WHEN** the app is killed
- **THEN** the application is heard as before the run

### Requirement: System audio permission
Before the first capture of an application in a process the system SHALL check that recording of system audio is allowed, without a sound the user can hear. When it is not allowed, the direction SHALL say so and where to allow it, SHALL NOT open a session with the provider and SHALL leave the application untouched.

#### Scenario: Denied
- **GIVEN** the user denied the recording of system audio
- **WHEN** a direction from Chrome starts
- **THEN** it reports that the recording is not allowed, nothing is sent to the provider, and Chrome is heard at full volume

#### Scenario: Quiet application
- **GIVEN** the recording is allowed
- **WHEN** the application plays nothing for a minute
- **THEN** no problem with the permission is reported

### Requirement: Platform without applications
Where applications are not supported, they SHALL NOT be offered, and a direction from an application device SHALL fail saying what is needed, while other directions run.

#### Scenario: macOS 13
- **WHEN** a config with an application device is used on macOS 13
- **THEN** its direction fails saying that macOS 14.2 is needed
