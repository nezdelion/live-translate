## ADDED Requirements

### Requirement: Device clients
Device status of a managed device SHALL list its clients, read from the audio graph at the time of the request: the application names of streams linked into a virtual speaker, or reading from a virtual microphone, each name once, sorted. Streams of this app from any of its processes (translation capture and playback, passthrough loopbacks) SHALL NOT be listed.

#### Scenario: Messenger on the virtual devices
- **GIVEN** Zoom plays into speaker `lt_listen` and records from microphone `lt_speak`
- **WHEN** device status is requested
- **THEN** `lt_listen` lists client `ZOOM VoiceEngine` (the stream's application name) and `lt_speak` lists the same name

#### Scenario: Two applications on one speaker
- **GIVEN** Firefox and Zoom both play into `lt_listen`
- **WHEN** device status is requested
- **THEN** `lt_listen` lists both names

#### Scenario: Only the app itself
- **GIVEN** a run captures `lt_listen` and its passthrough loopback is linked, and no other application uses it
- **WHEN** device status is requested
- **THEN** `lt_listen` lists no clients

#### Scenario: Stream without application name
- **WHEN** a stream without an application name plays into `lt_listen`
- **THEN** it is listed by its process binary, or by its node name when that is missing too

#### Scenario: Missing device
- **WHEN** device status is requested for a managed device that is missing
- **THEN** its client list is empty

### Requirement: Default output in the device list
The device list SHALL name the endpoint the system currently plays to by default, or none when it is unknown or cannot be read; a failure to read it SHALL NOT fail the list.

#### Scenario: Headphones are the default
- **GIVEN** the system default output is `alsa_output.usb-headset`
- **WHEN** the device list is requested
- **THEN** it names `alsa_output.usb-headset` as the default output

#### Scenario: Default unknown
- **WHEN** the audio server does not report a default output
- **THEN** the list is returned with no default output
