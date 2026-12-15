# virtual-devices Specification

## Purpose
Lets the user route application audio into translation and expose translated speech as a microphone, by managing virtual audio devices on the host audio system.

## Requirements

### Requirement: List audio endpoints
The system SHALL list the host's audio endpoints with a stable identifier, a human-readable description, a kind (`sink` for outputs applications play into, `source` for inputs/microphones) and, for devices managed by this app, the managed device id they belong to.

#### Scenario: Endpoints listed
- **WHEN** the user requests the device list
- **THEN** every sink and every source except sink monitors is returned with identifier, description, kind and managed device id if any

#### Scenario: Sink usable as a source
- **WHEN** a profile uses sink `video_in` as its source
- **THEN** the sink's monitor is captured; monitors are never listed as separate endpoints

#### Scenario: Audio server unavailable
- **WHEN** the device list is requested and the audio server is not reachable
- **THEN** the system returns an "audio server unavailable" error and does not crash

### Requirement: Device identifiers and descriptions
A managed device id SHALL be 1-48 characters of ASCII letters, digits, `_`, `-` and `.`, and SHALL NOT end in `.monitor` (that name means a sink's monitor). A description SHALL be 1-64 printable characters without `"`, `'` or `\`; spaces and non-ASCII letters SHALL be kept exactly in the live device and after restart.

#### Scenario: Invalid identifier
- **WHEN** the identifier is empty or contains a space
- **THEN** the request is rejected with a validation error and nothing is created

#### Scenario: Identifier ending in .monitor
- **WHEN** the identifier is `line.monitor`
- **THEN** the request is rejected with a validation error and nothing is created

#### Scenario: Description with spaces
- **WHEN** a device is created with description `Office Видео In`
- **THEN** the live device and the device recreated after an audio server restart both show `Office Видео In`

### Requirement: Create virtual input sink
The system SHALL create a virtual sink named by the managed id. Audio that applications play into it SHALL be capturable as a translation source and SHALL NOT be audible on the speakers.

#### Scenario: Sink created
- **WHEN** the user creates a virtual input sink `video_in` with description `Video-In`
- **THEN** a sink `video_in` described `Video-In` appears in the device list as managed device `video_in`

### Requirement: Create virtual microphone
A virtual microphone with id `<id>` SHALL consist of a playback sink `<id>_play` (where translated speech is played) and a source `<id>` that other applications can select as a microphone and that carries exactly what is played into `<id>_play`. A direction whose output is a microphone id SHALL play into its `<id>_play` sink.

#### Scenario: Microphone created
- **WHEN** the user creates a virtual microphone `translated` described `Translated-Mic`
- **THEN** the list contains managed sink `translated_play` and managed source `translated` described `Translated-Mic`, and audio played into `translated_play` is readable from `translated`

### Requirement: Name conflicts
Creating a device SHALL fail, creating nothing, when any endpoint name it would create already exists on the audio server or belongs to another managed device in the config.

#### Scenario: Backing sink name taken
- **WHEN** the user creates microphone `call` while a foreign sink `call_play` exists
- **THEN** creation fails with an error naming `call_play` and nothing is created

### Requirement: Safe device changes
Creating a device SHALL either fully succeed (live endpoints, config entry and persistence file consistent) or leave everything as before. Removing a device that fails part-way SHALL leave it listed as "partially removed" until a retry completes the removal.

#### Scenario: Partial removal
- **WHEN** removing a microphone unloads its source but unloading its playback sink fails
- **THEN** the device stays in the config marked "partially removed" and a retry completes the removal

#### Scenario: Orphaned device after a crash
- **WHEN** the app starts and finds a managed endpoint on the server that is not in the config
- **THEN** it is listed as an orphan and can be removed

#### Scenario: Second part fails
- **WHEN** the microphone's playback sink is created but creating its source fails
- **THEN** the playback sink is removed again, the config and persistence file are unchanged, and the error is reported

### Requirement: Orphans in a run
A run SHALL refuse an orphan (a managed endpoint not in the config) as its source or explicit output, naming it and the command that removes it. The system default output is not checked: the run's source is never an orphan, so an orphan sink there cannot feed the run back.

#### Scenario: Orphan in a run
- **WHEN** a run uses source `vm` whose device is no longer in the config but whose endpoints are still on the server
- **THEN** the run fails naming `vm` and `lt devices remove vm`, and nothing is captured or played

### Requirement: Remove managed devices
The system SHALL remove a managed device (all its endpoints) on request. It SHALL refuse to remove devices it does not manage, devices referenced by any saved profile (listing those profiles), and devices the active run of this user uses, in any process. Removing an id that is neither a managed device nor a leftover module created by this app SHALL fail naming the id, unless `--if-exists` is given (exit 0, nothing changes); other refusals stay errors.

#### Scenario: Managed device removed
- **WHEN** the user removes managed device `video_in`
- **THEN** it disappears from the audio server, the config and the persistence file

#### Scenario: Device referenced by a stopped profile
- **WHEN** the user removes `video_in` while stopped profile `video` uses it
- **THEN** removal is refused with an error naming `video`

#### Scenario: Foreign device protected
- **WHEN** the user asks to remove a device not managed by this app
- **THEN** the system refuses with an error and the device stays

#### Scenario: Unknown device
- **WHEN** the user removes `vidoe_in` (a typo) and no managed device or leftover module has that id
- **THEN** the removal fails with exit 1 and an error naming `vidoe_in`, and nothing changes

#### Scenario: Unknown device with --if-exists
- **WHEN** the user runs `lt devices remove vidoe_in --if-exists` and no such device exists
- **THEN** it exits 0 noting that there was nothing to remove, and nothing changes

#### Scenario: Device in use by a run in another process
- **GIVEN** `lt run video` is running in one terminal and uses `video_in`
- **WHEN** the user runs `lt devices remove video_in` in another terminal
- **THEN** removal is refused with an error naming profile `video`

### Requirement: Persist devices across restarts
The system SHALL let each managed device be marked persistent; persistent devices SHALL exist after an audio server restart or reboot without the app running. The app SHALL keep its persistence in its own file and SHALL NOT modify files it did not create.

#### Scenario: Persistent device survives restart
- **GIVEN** managed device `video_in` marked persistent
- **WHEN** the audio server restarts
- **THEN** `video_in` exists again without the app being started

#### Scenario: Non-persistent device
- **GIVEN** managed device `tmp_in` not marked persistent
- **WHEN** the audio server restarts
- **THEN** `tmp_in` is gone until the app recreates it

#### Scenario: Prototype file untouched
- **GIVEN** the Python prototype's persistence file exists
- **WHEN** the app creates or removes persistent devices
- **THEN** the prototype's file is unchanged

### Requirement: Ensure devices for a profile
Before starting a profile the system SHALL check all endpoints the profile references, and only if none is a missing non-managed endpoint or a managed name occupied by a foreign device, SHALL create the missing managed devices from their stored definitions.

#### Scenario: Missing device recreated on start
- **GIVEN** profile `video` uses managed sink `video_in` which currently does not exist
- **WHEN** profile `video` is started
- **THEN** `video_in` is created before capture begins

#### Scenario: Missing foreign device
- **GIVEN** a profile references a missing non-managed endpoint and a missing managed device
- **WHEN** the profile is started
- **THEN** start fails with an error naming the missing endpoint and nothing is created

### Requirement: Recovery only on request
Detecting orphaned managed endpoints and regenerating the persistence file SHALL happen only during device commands or an explicit reconcile command, never during read-only commands.

#### Scenario: Read-only command without audio server
- **WHEN** the user runs `lt providers list` over SSH with no audio server and no runtime directory
- **THEN** it succeeds and nothing is written

### Requirement: Strict routing
Streams to or from an endpoint named in a profile SHALL only ever carry audio while connected to that endpoint; when it is missing or the connection moves elsewhere, audio SHALL stop within 100 ms and the stream SHALL wait. Only an omitted output SHALL use the system default output, which SHALL be re-checked whenever the default changes.

#### Scenario: Default output would create a loop
- **GIVEN** a direction with omitted output whose profile captures sink `video_in`
- **WHEN** the system default output changes to `video_in`
- **THEN** the direction stops playing and reports an error instead of feeding its own source

#### Scenario: Explicit output missing
- **GIVEN** a direction with output `translated`
- **WHEN** the microphone `translated` is removed while the profile runs
- **THEN** translated speech is not played on the speakers or any other endpoint

### Requirement: Platform without virtual device support
On a platform backend that supports audio but cannot create virtual devices, device creation SHALL return an "unsupported on this platform" error while listing and using existing endpoints still work.

#### Scenario: Unsupported platform
- **WHEN** the user tries to create a device on such a platform
- **THEN** the system returns an "unsupported on this platform" error and listing still works
