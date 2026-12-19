## Purpose

Pass the original audio of virtual devices through to physical devices on the audio server, quietly under translation and at full volume whenever there is no translation.

## ADDED Requirements

### Requirement: Passthrough settings
A managed device SHALL have an optional `passthrough` (name of an endpoint: a sink for a speaker, a source for a microphone) and `original_volume` (linear amplitude 0.0-1.0; default 0.15 for a speaker and 0.0 for a microphone). Turning passthrough off SHALL keep nothing of it in the config.

#### Scenario: Speaker with passthrough
- **WHEN** the config has speaker `lt_listen` with `passthrough = "alsa_output.usb-headset"` and no `original_volume`
- **THEN** the device is valid with original volume 0.15

#### Scenario: Config without passthrough
- **WHEN** a config written before this change is loaded
- **THEN** it loads unchanged and its devices have no passthrough

### Requirement: Passthrough validation
Validation SHALL reject a passthrough that is empty, contains quotes or backslashes, is all digits, is `off`, is a default alias, is a monitor, or is an endpoint of any managed device; a passthrough on a device with an all-digit id; a target present on the server of the wrong kind; and an `original_volume` outside 0.0-1.0 or not a number. A target absent from the audio server SHALL be allowed.

#### Scenario: Passthrough into another virtual device
- **GIVEN** managed microphone `lt_speak`
- **WHEN** speaker `lt_listen` sets `passthrough = "lt_speak_play"`
- **THEN** validation fails naming the field, and nothing is created

#### Scenario: Numeric target
- **WHEN** a passthrough is set to `57`
- **THEN** validation fails, because a number would be taken as an object id

#### Scenario: Numeric device id
- **GIVEN** speaker `52`
- **WHEN** a passthrough is set on it
- **THEN** validation fails naming the id

#### Scenario: Microphone target is a sink
- **WHEN** microphone `lt_speak` sets as passthrough the name of an existing sink
- **THEN** validation fails naming the expected kind

### Requirement: Passthrough loopback
A device with `passthrough` SHALL have exactly one loopback on the audio server: from the speaker's monitor into the target sink, or from the target source into the microphone's backing sink. The loopback SHALL be created after the device's endpoints and removed before them, SHALL be part of device creation, removal, orphan detection and the persistence file, and SHALL be identified by its properties, not by a stored index.

#### Scenario: Original reaches headphones with no run
- **GIVEN** speaker `lt_listen` with passthrough to the headphones and no run
- **WHEN** a player plays into `lt_listen`
- **THEN** the sound is heard in the headphones at full volume

#### Scenario: Microphone passes the user's voice with no run
- **GIVEN** microphone `lt_speak` with passthrough from the built-in microphone and no run
- **WHEN** the user speaks
- **THEN** an application recording `lt_speak` receives the voice at full volume

#### Scenario: Create fails at the loopback
- **WHEN** creating microphone `lt_speak` with passthrough through the engine API succeeds for its endpoints but loading the loopback fails
- **THEN** the endpoints are removed again, config and persistence file are unchanged, and the error is reported

#### Scenario: Orphan loopback
- **WHEN** the server has a passthrough loopback marked with an id that is not in the config
- **THEN** it is listed as an orphan and can be removed

### Requirement: Passthrough repair
`ensure` SHALL make the loopbacks of configured devices match the config: create a missing one, replace one with another target, unload duplicates and loopbacks of devices without passthrough, and leave a loopback waiting for its target alone.

#### Scenario: Missing loopback recreated
- **GIVEN** speaker `lt_listen` with passthrough whose endpoints exist and whose loopback was unloaded
- **WHEN** a run starts
- **THEN** exactly one passthrough loopback for `lt_listen` exists again, and the endpoints are not recreated

#### Scenario: Leftover of an interrupted change
- **GIVEN** the config has target `A` for `lt_listen` but the server has its loopback to `B`
- **WHEN** a run starts
- **THEN** exactly one loopback for `lt_listen` exists, and it goes to `A`

### Requirement: Strict passthrough target
A passthrough SHALL play only into, or record only from, the node the audio server resolves for its target name: while the target is absent it SHALL be silent, SHALL NOT move to another device, and SHALL link again when the target appears. The system SHALL NOT claim that the target is physical hardware.

#### Scenario: Headphones disconnected
- **WHEN** the passthrough target of `lt_listen` disappears
- **THEN** the original is not played on any other device, and it plays again in the headphones when they reconnect

#### Scenario: Headphones connected after login
- **GIVEN** persistent speaker `lt_listen` with passthrough to Bluetooth headphones that are off when the audio server starts
- **WHEN** the headphones connect
- **THEN** the original plays in them without any `lt` command

#### Scenario: Default output changes
- **WHEN** the default output changes while the passthrough target of `lt_listen` is absent
- **THEN** the original is not played on the new default output

### Requirement: Persistent passthrough
A persistent device SHALL keep its passthrough after an audio server restart or reboot, at 100% volume, without the app running.

#### Scenario: Server restart
- **GIVEN** persistent speaker `lt_listen` with passthrough whose volume was 15% during a run
- **WHEN** the audio server restarts with no app running
- **THEN** the device and its passthrough exist again at 100%

### Requirement: Volume during translation
While a run is active, every device controlled by a direction with speech output (the speaker that is its input, the microphone whose backing sink is its resolved output) SHALL be at its `original_volume` while at least one controlling direction translates, and at 100% while none does. A direction SHALL count as translating from the run start until it loses translation. A transcript-only direction SHALL control no device.

#### Scenario: Quiet original under translation
- **GIVEN** speaker `lt_listen` with original volume 0.15, input of a running direction
- **WHEN** the direction translates
- **THEN** the original plays in the headphones at 15% amplitude under the translated speech

#### Scenario: Microphone during translation
- **GIVEN** microphone `lt_speak` with original volume 0, output of a running direction
- **WHEN** the direction translates
- **THEN** the virtual microphone carries only translated speech

#### Scenario: Subtitles only
- **GIVEN** speaker `lt_listen` with passthrough, input of a direction whose provider has no speech output
- **WHEN** the profile runs
- **THEN** the original stays at 100%

### Requirement: Fallback on translation loss
A direction SHALL count as having lost translation when 4 s have passed since the first loud chunk left without non-empty translated audio and at least 2 s of loud input have been captured since the last answer, until such audio arrives; and while it is in Error, SourceUnavailable or OutputUnavailable. Silence or one short sound SHALL never cause loss. When the run stops, fails, is cancelled or switches profile, its devices SHALL return to 100%.

#### Scenario: Provider accepts audio but stops answering
- **GIVEN** microphone `lt_speak` with original volume 0, output of a direction whose session is set up
- **WHEN** the user keeps speaking and the provider returns no audio for more than 4 s, then answers again
- **THEN** the virtual microphone carries the user's original voice at 100% from about 4 s after the speech began until translated audio arrives, then returns to 0%

#### Scenario: Slow send
- **WHEN** sending to the provider is held for 2 s while the user keeps speaking and no answer has come for 3 s
- **THEN** the device goes to 100% at 4 s, not after the send completes

#### Scenario: Empty answers
- **WHEN** the provider answers ongoing speech only with empty audio chunks and text for more than 4 s
- **THEN** the direction counts as having lost translation

#### Scenario: Quota on reconnect
- **GIVEN** a duplex run: A from speaker `lt_listen` to the headphones, B from the microphone to `lt_speak`, both translating
- **WHEN** A's session is replaced, the provider answers 429 for longer than 4 s while A's input keeps playing speech, then accepts
- **THEN** `lt_listen`'s passthrough goes to 100% and back after A's translated audio returns, and `lt_speak` stays at its original volume

#### Scenario: Invalid key
- **WHEN** a run ends with a fatal invalid-key error
- **THEN** all passthroughs it controlled return to 100%

#### Scenario: Pause in a video
- **GIVEN** a translating direction whose last speech was answered
- **WHEN** its input is silent for 60 s
- **THEN** the passthrough volume does not change

#### Scenario: Short sound without answer
- **WHEN** the input has a clap of two loud chunks that the provider never answers, followed by silence
- **THEN** the passthrough volume does not change

#### Scenario: Output unavailable
- **GIVEN** microphone `lt_speak` with original volume 0, controlled by a direction whose output is unavailable
- **WHEN** translated audio arrives from the provider
- **THEN** `lt_speak` stays at 100% until the output is available again

### Requirement: Applying passthrough volume
Volume changes SHALL be applied latest-wins, without blocking stop, status or run events. While a run is active the engine SHALL compare the actual volume of every managed passthrough with its target (the effective target for controlled devices, 100% for the others) after each change and at least every 5 s, and correct it.

#### Scenario: Fast recovery
- **WHEN** a direction loses translation and recovers before the 100% change has been applied
- **THEN** the final applied volume is the original volume

#### Scenario: Stream recreated during a run
- **GIVEN** a translating direction with the original of `lt_listen` at 15%
- **WHEN** the loopback stream is recreated at 100% with the same index while the direction keeps translating
- **THEN** a correction to 15% starts within 5 s

#### Scenario: Device left by the previous profile
- **GIVEN** profile A set `lt_speak` to 0%, A was switched to profile B that does not use `lt_speak`, and the restore of `lt_speak` failed once
- **WHEN** B runs
- **THEN** `lt_speak` is set to 100% at a later reconcile

### Requirement: Restoring volume after a run
After a run ends, its passthroughs SHALL be restored to 100% in the background, retried until success, a new run or shutdown, and each attempt SHALL be made only while no other process holds an active run. The run ending SHALL NOT wait for the restore; shutdown SHALL try within its deadline and name devices left unrestored.

#### Scenario: Audio server not answering at stop
- **WHEN** the run stops while volume commands hang
- **THEN** stop returns and `RunEnded` is published within their usual limits, and `lt run` prints the devices left unrestored

#### Scenario: Another process starts a run before the retry
- **GIVEN** the tray app's run ended and its restore to 100% failed
- **WHEN** `lt run` starts a run with the original at 15% before the tray retries
- **THEN** the volume stays at 15% for `lt run`'s run

### Requirement: Live passthrough volume
Changing `original_volume` SHALL save it without restarting a running profile and SHALL take effect within a second while the audio server answers normally. During a fallback the device SHALL stay at 100% and the new value SHALL apply when translation resumes.

#### Scenario: Volume slider during a video
- **GIVEN** a running direction translating from `lt_listen`
- **WHEN** the original volume is set to 0.30
- **THEN** the original plays at 30% amplitude within a second, and no `RunEnded` or new `RunStarted` is published

#### Scenario: Slider during a fallback
- **GIVEN** `lt_speak` at 100% because translation is lost
- **WHEN** the original volume is set to 0.10
- **THEN** `lt_speak` stays at 100% and goes to 10% when translation resumes

### Requirement: Live passthrough target
Changing or removing the passthrough target SHALL save it without restarting a running profile, replace the loopback, and give the new loopback the current effective volume. A failed change SHALL report the error and restore the old state when possible; repeating the command SHALL repair what is left and SHALL change nothing when config and graph already match.

#### Scenario: Other headphones
- **WHEN** the passthrough target of `lt_listen` changes during a run with the original at 15%
- **THEN** the original plays in the new headphones at 15%, nothing of it plays in the old ones, and the run continues

### Requirement: Passthrough changes during another process's run
With an active run in another process that uses the device, setting or removing its passthrough SHALL be refused with that run's profile and PID before anything changes.

#### Scenario: Run in another process
- **GIVEN** the tray app runs a profile using `lt_speak`
- **WHEN** `lt devices passthrough lt_speak off` runs in a terminal
- **THEN** it is refused naming the profile and PID, and the loopback, config and persistence file are unchanged

### Requirement: Restore after a crash
The engine SHALL provide a restore that, under the state lock and only when no process holds an active run, sets every managed passthrough to 100% before a run can start. An unreadable run lease SHALL count as an active run. `lt run` SHALL call it before starting; the tray app calls it at start. No other command SHALL call it.

#### Scenario: Run crashed during a call
- **GIVEN** a process crashed while the microphone passthrough was at 0%
- **WHEN** `lt run` starts another profile that does not use that microphone
- **THEN** the microphone passthrough is back at 100%

#### Scenario: Device command after a crash
- **GIVEN** a process crashed while the microphone passthrough was at 0%
- **WHEN** `lt devices remove typo --if-exists` runs
- **THEN** nothing changes, the passthrough included

### Requirement: Passthrough status and events
Device status SHALL include each device's passthrough target, original volume, current volume read from the server (unknown when the loopback is missing), link state (linked, waiting for target, missing), and the target volume with its reason and whether it is applied, with or without a run. The engine SHALL publish `Passthrough { device, target_volume, applied, reason }` when a device's target volume changes and when applying it starts or stops failing.

#### Scenario: Original reaching the call
- **WHEN** the last direction controlling `lt_speak` loses translation and the 100% write succeeds
- **THEN** a `Passthrough` event for `lt_speak` with target volume 1.0, reason "translation lost" and `applied: true` is published, and device status shows volume 1.0 with the same reason

#### Scenario: User sets 100%
- **WHEN** the original volume of `lt_speak` is set to 1.0 during translation
- **THEN** the event and device status carry reason "user change", not "translation lost"

#### Scenario: Retry succeeds
- **WHEN** setting `lt_speak` to 0% failed and a later attempt succeeds
- **THEN** an event with `applied: false` is followed by an event with `applied: true`

### Requirement: Passthrough status during another process's run
While another process holds the run, device status in this process SHALL show the target volume, reason and applied state as unknown and name the run's profile and PID.

#### Scenario: Tray opened during a terminal run
- **GIVEN** `lt run` holds `lt_speak` at 0%
- **WHEN** the tray app reads device status
- **THEN** it shows volume 0, unknown target and reason, and names `lt run`'s profile and PID

### Requirement: Different fallback microphone
A run start and a live target change SHALL warn when a direction's input differs from the passthrough source of the microphone it outputs to.

#### Scenario: Headset in, built-in passthrough
- **WHEN** a run translates from a headset microphone into `lt_speak` whose passthrough is the built-in microphone
- **THEN** the run starts with a warning that on translation loss the virtual microphone carries the built-in microphone

### Requirement: Passthrough feedback check
Audio a profile plays, followed through speaker passthroughs, SHALL NOT reach the input of any of its directions. The check SHALL run on profile save with explicit outputs, at run start and on every default output change with the resolved default (a direction that would close the path stops playing with an error, like a direct loop), and before a live target change, which SHALL be refused when it would close such a path.

#### Scenario: Loop through headphones
- **GIVEN** speaker `lt_listen` passes through to headphones `H`
- **WHEN** a profile has a direction with `input = "H"` and a direction playing translation into `lt_listen`
- **THEN** the profile is refused naming the path `lt_listen` to `H`

#### Scenario: Default output closes the loop
- **GIVEN** a running direction with input `H` and omitted output, and speaker `S` with passthrough to `H`
- **WHEN** the default output changes from `K` to `S`
- **THEN** the direction stops playing and reports the loop, and resumes playing when the default changes back to `K`

#### Scenario: Live change creates a loop
- **GIVEN** a running profile translating from `H` into `lt_listen`, whose passthrough goes to `K`
- **WHEN** the passthrough of `lt_listen` is changed to `H`
- **THEN** the change is refused naming the path, and the old loopback stays
