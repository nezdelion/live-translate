# Spec Delta

## Purpose

Lets the user manage devices, translation providers, API keys and translation profiles and watch the current run in a window, without editing config files or using the CLI.

## ADDED Requirements

### Requirement: Window structure
The settings window SHALL have pages: Run (live view), Profiles, Devices, Providers, Keys, General, About. It SHALL remember its size and last page between openings and app restarts in a UI state file separate from the config; a missing or corrupt file SHALL fall back to defaults and a stored size SHALL be clamped to the screen.

#### Scenario: Reopen
- **GIVEN** profiles exist and the window is opened without an explicit target
- **WHEN** the user reopens settings from the tray, also after an app restart
- **THEN** the window opens on the last used page with the last size

### Requirement: Page on open
The page shown on open SHALL be chosen in this order: an explicit target (tray About, a notification), then Profiles when no profiles exist, then the last page, else Run.

#### Scenario: No profiles
- **GIVEN** the last page was Keys and no profiles exist
- **WHEN** the user opens settings from the tray
- **THEN** the window opens on the Profiles page

### Requirement: Load errors
Each page SHALL show a failure to load its own data (profiles, devices, providers, keys) with the engine's message and Retry, instead of an empty list or a first-run hint; a failure of one page SHALL not hide data of another.

#### Scenario: Audio server down
- **WHEN** the audio server is unavailable
- **THEN** the Devices page shows the error with Retry and the Profiles page still lists the profiles

### Requirement: Run page
The Run page SHALL show the running profile (or a profile picker with Start, preselecting the last profile), per-direction state, the last 50 heard and 50 said transcript lines per direction, and usage and cost of the current run, updated live.

#### Scenario: Live transcripts
- **WHEN** the engine emits transcript events while the window is shown
- **THEN** the Run page model is updated within 500 ms of receiving each event, without waiting for the end of the turn, newest at the bottom, keeping the last 50 heard and 50 said lines per direction

#### Scenario: Start and stop
- **WHEN** the user picks a profile and presses Start, then Stop
- **THEN** the profile starts and stops exactly as via the tray, and the page shows the final usage

### Requirement: Transcript lines
A transcript line SHALL hold the fragments of one direction and kind (heard or said) received between two `TurnEnd` events of that direction. Lines SHALL be cleared when a new run starts. After an event gap the open lines SHALL be closed and a "some lines were skipped" marker added.

#### Scenario: Event gap
- **WHEN** the event stream reports missed events during a run
- **THEN** the open lines are closed and a skipped marker follows them

### Requirement: Devices page
The Devices page SHALL list audio endpoints and managed devices merged by device id: managed devices with their state (present, missing, partially present), orphaned managed devices, and foreign endpoints. It SHALL let the user create a virtual input sink or virtual microphone (id, description, persist), toggle persist, and remove managed and orphaned devices; foreign endpoints SHALL have no Remove action.

#### Scenario: Create device
- **WHEN** the user creates input sink `video_in` with description `Video-In` and persist on
- **THEN** it appears in the list as managed and persistent

#### Scenario: Missing non-persistent device
- **WHEN** the audio server restarted and a non-persistent managed device is no longer live
- **THEN** it is listed as missing, and profiles referencing it keep the selection marked as missing

#### Scenario: Unsupported platform
- **WHEN** the platform has no device backend
- **THEN** create buttons are disabled and the page shows the engine's explanation

### Requirement: Device action errors
Errors from device actions SHALL be shown next to the action; a failed persist toggle SHALL revert, and after any failed create or remove the list SHALL be reloaded so a partially removed device shows its actual state.

#### Scenario: Device in use
- **WHEN** the user removes a managed device that a profile references
- **THEN** removal is refused with the engine's message next to the action and the device stays in the list

#### Scenario: Partial removal
- **WHEN** removing a virtual microphone removes only part of it
- **THEN** the error is shown, the device is listed as partially present, and Remove can be retried

### Requirement: Providers page
The Providers page SHALL list provider instances with kind, effective session and REST endpoints, endpoint overrides, model, prices and availability, show each kind's declared capabilities, and let the user add, edit and delete instances. New instances SHALL be offered the kinds of existing available instances plus the built-in `gemini-live`. Deleting a provider that still has keys SHALL be refused with the list of those keys.

#### Scenario: Custom endpoint
- **WHEN** the user adds provider `gemini-proxy` of kind `gemini-live` with endpoint `wss://proxy.example/ws`
- **THEN** it is saved and becomes selectable when adding keys, and the values of all other config entries are unchanged

#### Scenario: Concurrent config change
- **WHEN** the config changed elsewhere after the page loaded it and the user saves a provider
- **THEN** save is refused as changed elsewhere, the user's input stays in the form, and Reload is offered

#### Scenario: Insecure endpoint
- **WHEN** the user enters a remote `ws://` endpoint
- **THEN** save is refused and the endpoint field shows that only loopback may use unencrypted transport

### Requirement: Endpoint approval
After a provider's effective endpoints change, the UI SHALL list the new session and REST endpoints and offer to approve each of its keys. Before approving, the UI SHALL re-read the key and its provider and ask again if the key's provider or the endpoints differ from what was shown. If the running profile uses the provider, saving the endpoint change SHALL first stop the run, and the profile SHALL be started again only by the user.

#### Scenario: Endpoint change needs key approval
- **WHEN** the user changes a provider's endpoint while it has keys
- **THEN** the UI lists the new endpoints with Approve per key; unapproved keys are shown as "needs approval" with Approve on the Keys page

#### Scenario: Endpoints changed before approval
- **WHEN** the provider's endpoints or the key's provider change elsewhere between showing the approval and the user approving
- **THEN** the UI shows the current data and asks again instead of approving

#### Scenario: Endpoint change of the running provider
- **WHEN** the user saves a new endpoint for the provider of the running profile
- **THEN** the run stops before the change is saved and stays stopped after approval until the user starts it

### Requirement: Keys page
The Keys page SHALL list keys with name, provider, tier, origin (keyring / env, or "value unavailable" with the reason), fallback environment variable, approval and verification result, and let the user add (provider picker, masked value, optional env variable; a value or an env variable is required), replace the value, set or clear the env variable, approve, remove and verify keys. Warnings returned by these actions SHALL be shown.

#### Scenario: Add key
- **GIVEN** the keyring is available
- **WHEN** the user adds key `work` for provider `gemini` with tier `paid` and a value
- **THEN** the field is cleared after saving, the list shows `work`, `gemini`, `paid`, `keyring`, and no UI element shows the value

#### Scenario: Replace key of the running profile
- **WHEN** the user replaces the value of a key the running profile uses
- **THEN** the UI says that the running profile keeps the old value until it is restarted

### Requirement: Key values stay secret
Key values SHALL never be displayed, copied out of the value field, or written to UI state, notifications or logs; the value field SHALL be cleared after save, on cancel and when the window hides.

#### Scenario: Hide with a pending value
- **WHEN** the user types a key value and closes the window without saving
- **THEN** the value field is empty when the window is shown again

### Requirement: Key verification
Verify SHALL show per key one of: valid, invalid key, permission denied, model or configuration error, quota exceeded, network or TLS error, or could not check (no value, not approved, unknown provider kind, server error), each with a sanitized reason, plus report warnings; free keys show the free-tier data-use note. A failure of the whole check SHALL end the progress state.

#### Scenario: Verify
- **WHEN** the user presses Verify
- **THEN** each key shows its result with the reason, or the page shows the error of the whole check

### Requirement: Stale verification results
A key's result SHALL be discarded when the key's observable state (origin, provider, approval, value length) or its provider changed after the check started; a replacement by another process with identical observable state is not detected.

#### Scenario: Key changed during verification
- **WHEN** the user replaces a key's value or changes its provider's model while verification is running
- **THEN** that key shows "not checked" afterwards instead of the stale result

### Requirement: Profiles page
The Profiles page SHALL let the user create, edit, rename, duplicate and delete profiles with one or two directions, each editable with every direction option from the profiles spec: source (sources, or sinks via their monitor), output (sinks, virtual microphones, or "System default"), target and source language, key (grouped by provider), voice (default: provider's default), speed, echo, gate threshold, idle close.

#### Scenario: Validation feedback
- **WHEN** the user saves a profile with an invalid field (for example speed 4.0)
- **THEN** save is refused and the invalid field is highlighted with the engine's validation message; every error returned is shown, errors without a matching field at the direction or form level

#### Scenario: Profile changed elsewhere
- **WHEN** the profile was changed by another process after the form loaded it and the user saves
- **THEN** save is refused as changed elsewhere and the user can reload or overwrite

#### Scenario: Run owned by another process
- **WHEN** the user edits a profile that `lt run` is running in another process
- **THEN** saving is refused with the engine's message naming that process

### Requirement: Saving the running profile
After saving changes to the running profile, the UI SHALL report one of: restarted with the new settings (a new run of that profile started), saved but stopped with the error (the restart failed), saved without restart (rename or price-only change), or saved with the restart result unknown (events were missed), together with the current state.

#### Scenario: Edit running profile
- **WHEN** the user changes the speed of the running profile and the restart succeeds
- **THEN** the UI says the profile restarted with the new settings, even though the old run ended first

#### Scenario: Restart fails
- **WHEN** the user changes the source of the running profile to a missing device
- **THEN** the UI says the settings were saved but the profile is stopped, with the error

### Requirement: Options follow provider capabilities
The direction form SHALL hide options that the provider of the selected key does not support (voice, echo, source language; output and speed for transcript-only providers), SHALL show the source language as required when the provider needs it, SHALL restrict the target language to the provider's fixed list when it has one, and SHALL re-evaluate all of this whenever the key changes.

#### Scenario: Provider without voices
- **WHEN** the user switches a direction to a key whose provider does not support voice selection
- **THEN** the voice picker disappears and a previously chosen voice is cleared with a visible note

#### Scenario: Transcript-only provider
- **GIVEN** the direction's target language is supported by the new provider and its required fields are filled
- **WHEN** the user switches the direction to a key of a transcript-only provider
- **THEN** output and speed disappear, the saved direction has no output and speed 1.0, and saving succeeds

### Requirement: Key change normalization
When the key of a direction changes, values of options the new provider does not support SHALL be reset (unset, off, speed 1.0) with a visible note, and a target language outside the new fixed list SHALL be cleared and required again. When the voice list cannot be loaded, the picker SHALL offer only the provider default with the reason and keep a saved voice.

#### Scenario: Unsupported target language
- **WHEN** the user switches a direction to a key whose provider has a fixed language list without the current target
- **THEN** the target is cleared and save asks for a target language

### Requirement: General page
The General page SHALL offer: auto-start last profile and launch at login. With auto-start on, the app SHALL start the last successfully started profile once at app start; if there is none it stays stopped without error, and if another process runs translation it shows that process and does not stop it.

#### Scenario: Toggle auto-start
- **GIVEN** a last profile exists and no other process runs translation
- **WHEN** the user enables auto-start
- **THEN** the next app start runs the last used profile

### Requirement: Price edits apply to cost
Prices edited on the Providers page SHALL be used for the cost on the Run page and tray tooltip: the current run's cost is recomputed with the new prices, and both show it within 5 seconds even while idle.

#### Scenario: Change price
- **WHEN** the user changes the output price of provider `gemini`
- **THEN** the cost of directions using `gemini` keys in the current run is recomputed with the new price, also while idle

### Requirement: UI stays responsive
The UI SHALL never block on engine commands, network or audio; long operations SHALL show progress and can complete while the user keeps interacting.

#### Scenario: Slow key verification
- **WHEN** key verification takes 10 seconds because of the network
- **THEN** the window remains interactive and shows a progress indicator on the Keys page
