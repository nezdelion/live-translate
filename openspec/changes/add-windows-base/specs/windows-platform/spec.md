# Spec Delta

## Purpose

The app on Windows: devices, audio streams, host services, window and tray.

## ADDED Requirements

### Requirement: Windows audio devices
Every active output SHALL be listed as a sink and every active input as a source, with a name that stays the same after a reconnect and a reboot and the name shown by Windows as description.

#### Scenario: Reconnected headset
- **GIVEN** a direction plays into a USB headset
- **WHEN** the headset is unplugged and plugged in again
- **THEN** it has the same name and the translation plays in it again

### Requirement: Streams on Windows
Capture and playback SHALL use exactly the named device and SHALL NOT move to another one when it disappears. An output SHALL be usable as the input of a direction; while it plays nothing, the direction SHALL get silence. An omitted output SHALL follow the default output of the system.

#### Scenario: Sound of an output
- **WHEN** a direction captures the speakers and plays into headphones
- **THEN** what plays on the speakers is translated into the headphones

#### Scenario: Same output twice
- **WHEN** a direction captures the speakers and plays into them
- **THEN** the profile is refused as a feedback loop

#### Scenario: Default output changes
- **WHEN** the user picks another output in Windows during a run without a set output
- **THEN** the translation continues on that output

### Requirement: Microphone access on Windows
When Windows does not allow the microphone to the app, the direction SHALL say so and name the page of Settings.

#### Scenario: Access denied
- **GIVEN** desktop apps are not allowed to use the microphone
- **WHEN** a direction captures a microphone
- **THEN** it reports that and where to allow it

### Requirement: Host services on Windows
The run lease, the state lock and durable writes SHALL work as on Linux. The config SHALL be in `%APPDATA%\live-translate`, unless `XDG_CONFIG_HOME` is set, and key values in the Credential Manager. The default language SHALL come from the language of the Windows interface when the environment names none.

#### Scenario: Two processes
- **GIVEN** the app runs a profile
- **WHEN** `lt run` starts in a terminal
- **THEN** it is refused naming the profile and PID

### Requirement: App on Windows
The app SHALL have a window and a tray icon with the same states and menu as on Linux, SHALL open no console window, and a second launch SHALL show the window of the first. Launch at login SHALL work from settings without administrator rights.

#### Scenario: Second launch
- **GIVEN** the app runs with the window hidden
- **WHEN** the user starts it again
- **THEN** the window of the running app is shown and no second icon appears
