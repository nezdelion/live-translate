# Spec Delta

## Purpose

The app on macOS: devices, audio streams, host services, window and tray.

## ADDED Requirements

### Requirement: Supported systems
The app SHALL build and start on macOS 12 and later, on Intel and Apple Silicon. A function of a newer system SHALL be looked up at run time, so that its absence never prevents the start.

#### Scenario: Old system
- **WHEN** `lt devices list` runs on macOS 12
- **THEN** it lists the devices and exits 0

### Requirement: Core Audio devices
Every Core Audio output SHALL be listed as a sink `out:<UID>` and every input as a source `in:<UID>`, with the name shown by the system as description. A virtual driver with both SHALL be listed only as a sink, and it SHALL be the only kind of sink that can be the input of a direction. Characters not allowed in names SHALL be percent-encoded. The name SHALL be the same after a reconnect and a reboot. Private devices of the app SHALL NOT be listed.

#### Scenario: Headset with one UID
- **GIVEN** a USB headset whose microphone and headphones share a UID
- **WHEN** a direction captures its microphone and another plays into its headphones
- **THEN** the profile is valid and both run

#### Scenario: Loopback driver
- **WHEN** a virtual driver with an input and an output is installed
- **THEN** it is listed once, as a sink, and can be the input of a direction

#### Scenario: Headphones as input
- **WHEN** a direction captures `out:` of ordinary headphones
- **THEN** it reports that the sound of this device can only be taken through a loopback driver

#### Scenario: Loop through a driver
- **WHEN** a profile captures `out:BlackHole2ch_UID` and plays into it
- **THEN** the profile is refused as a feedback loop

### Requirement: Streams on macOS
Capture and playback SHALL use exactly the named device. When it disappears, the direction SHALL report it unavailable and SHALL NOT move to another device; when it returns, the stream SHALL continue. An omitted output SHALL follow the default output of the system, except while that output is an input of the run: then nothing plays and the output is reported unavailable.

#### Scenario: Headphones unplugged
- **GIVEN** a direction plays into USB or Bluetooth headphones
- **WHEN** they are unplugged and plugged in again
- **THEN** nothing of the translation is played on the speakers of the Mac, and the translation plays in the headphones again

#### Scenario: Default output changes
- **WHEN** the user picks another output in the system during a run without a set output
- **THEN** the translation continues on that output

#### Scenario: Combined device
- **GIVEN** a direction captures BlackHole
- **WHEN** its output is a multi-output device that BlackHole is a part of
- **THEN** nothing is played, and the output is reported as playing into a source of the run

#### Scenario: Default output becomes the input
- **GIVEN** a run captures BlackHole and plays into the default output
- **WHEN** the user makes BlackHole the default output, and later the headphones again
- **THEN** nothing of the translation plays into BlackHole, and it plays in the headphones again

### Requirement: Microphone permission
Before capturing an input the app SHALL have the microphone permission of macOS, asking for it when the user has not decided yet. Without it the direction SHALL fail with a message that names the page of the system settings, and SHALL NOT send silence as sound.

#### Scenario: First use
- **GIVEN** the user has not decided yet
- **WHEN** a direction captures an input and the user allows it in the question of the system
- **THEN** the translation starts without a restart of the app

#### Scenario: Permission denied
- **GIVEN** the user denied the microphone
- **WHEN** a direction captures a microphone
- **THEN** it reports that the microphone is not allowed and where to allow it

### Requirement: Host services on macOS
The run lease, the state lock and durable writes SHALL work as on Linux without `XDG_RUNTIME_DIR`. The config, the list of keys and the lock files SHALL be in `~/Library/Application Support/live-translate`, unless `XDG_CONFIG_HOME`, `XDG_STATE_HOME` or `XDG_RUNTIME_DIR` is set, and key values in the Keychain. The default language SHALL come from the system settings when the environment names none.

#### Scenario: Two processes
- **GIVEN** the app runs a profile
- **WHEN** `lt run` starts in a terminal
- **THEN** it is refused naming the profile and PID

### Requirement: App on macOS
The app SHALL be a bundle with a window and an icon in the menu bar with the same states and menu as on Linux. Launch at login SHALL work from settings and take effect without administrator rights.

#### Scenario: Launch at login
- **WHEN** the user turns on launch at login and logs in again
- **THEN** the app is running, and turning the option off stops that
