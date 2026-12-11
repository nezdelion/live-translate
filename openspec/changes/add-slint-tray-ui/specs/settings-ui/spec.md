# Spec Delta

## Purpose

Lets the user manage devices, translation providers, API keys and translation profiles and watch the current run in a window, without editing config files or using the CLI.

## ADDED Requirements

### Requirement: Window structure
The settings window SHALL have pages: Run (live view), Profiles, Devices, Providers, Keys, General, About. It SHALL remember its size and last page between openings and app restarts in a UI state file separate from the config; opening a specific page from the tray or a notification SHALL override the last page.

#### Scenario: Reopen
- **WHEN** the user reopens settings from the tray
- **THEN** the window opens on the last used page with the last size

### Requirement: Run page
The Run page SHALL show the running profile (or a profile picker with Start), per-direction state, the last 50 transcript lines per direction (heard and said), and usage and cost of the current run, updated live.

#### Scenario: Live transcripts
- **WHEN** the engine emits transcript events
- **THEN** the Run page shows them within 500 ms, newest at the bottom, keeping the last 50 per direction

#### Scenario: Start and stop
- **WHEN** the user picks a profile and presses Start, then Stop
- **THEN** the profile starts and stops exactly as via the tray, and the page shows the final usage

### Requirement: Devices page
The Devices page SHALL list audio endpoints (managed ones marked), and let the user create a virtual input sink or virtual microphone (id, description, persist), toggle persist, and remove managed devices. Errors from the engine SHALL be shown next to the action.

#### Scenario: Create device
- **WHEN** the user creates input sink `video_in` with description `Video-In` and persist on
- **THEN** it appears in the list as managed and persistent

#### Scenario: Unsupported platform
- **WHEN** the platform cannot create devices
- **THEN** create buttons are disabled with an explanation, and the list still shows endpoints

### Requirement: Providers page
The Providers page SHALL list provider instances with kind, session endpoint, REST endpoint, model, prices and availability, show each kind's declared capabilities, and let the user add, edit and delete instances. Deleting a provider that still has keys SHALL be refused with the list of those keys.

#### Scenario: Custom endpoint
- **WHEN** the user adds provider `gemini-proxy` of kind `gemini-live` with endpoint `wss://proxy.example/ws`
- **THEN** it is saved and becomes selectable when adding keys

#### Scenario: Endpoint change needs key approval
- **WHEN** the user changes a provider's endpoint while it has keys
- **THEN** the UI asks to approve its keys for the new endpoint, and unapproved keys are shown as "needs approval" on the Keys page

#### Scenario: Insecure endpoint
- **WHEN** the user enters a remote `ws://` endpoint
- **THEN** save is refused and the endpoint field shows that only loopback may use unencrypted transport

### Requirement: Keys page
The Keys page SHALL list keys with name, provider, tier, origin (keyring / env), fallback environment variable and verification result, and let the user add (provider picker, value entered in a masked field, optional env variable), replace, edit the env variable, remove and verify keys. Key values SHALL never be displayed or copied out.

#### Scenario: Add key
- **WHEN** the user adds key `work` with tier `paid` and a value
- **THEN** the field is cleared after saving, the list shows `work`, `gemini`, `paid`, `keyring`, and no UI element shows the value

#### Scenario: Verify
- **WHEN** the user presses Verify
- **THEN** each key shows one of valid, invalid key, permission denied, model or configuration error, quota exceeded, network or TLS error (with sanitized reason), and a same-key warning when applicable; free keys show the free-tier data-use note

### Requirement: Profiles page
The Profiles page SHALL let the user create, edit, rename, duplicate and delete profiles with one or two directions, each editable with every direction option from the profiles spec: source (sources, or sinks via their monitor), output (sinks, virtual microphones, or "System default"), target and source language, key (grouped by provider), voice (default: provider's default), speed, echo, gate threshold, idle close.

#### Scenario: Validation feedback
- **WHEN** the user saves a profile with an invalid field (for example speed 4.0)
- **THEN** save is refused and the invalid field is highlighted with the engine's validation message

#### Scenario: Edit running profile
- **WHEN** the user saves changes to the running profile
- **THEN** the UI says either that the profile restarted with the new settings or, if restart failed, that the settings were saved but the profile is stopped, with the error

#### Scenario: Run owned by another process
- **WHEN** the user edits a profile that `lt run` is running in another process
- **THEN** saving is refused with the engine's message naming that process

### Requirement: Options follow provider capabilities
The direction form SHALL hide options that the provider of the selected key does not support (voice, echo, source language; output and speed for transcript-only providers), SHALL restrict the target language to the provider's fixed list when it has one, and SHALL re-evaluate all of this whenever the key changes.

#### Scenario: Provider without voices
- **WHEN** the user switches a direction to a key whose provider does not support voice selection
- **THEN** the voice picker disappears and a previously chosen voice is cleared with a visible note

### Requirement: General page
The General page SHALL offer: auto-start last profile and launch at login.

#### Scenario: Toggle auto-start
- **WHEN** the user enables auto-start
- **THEN** the next app start runs the last used profile

### Requirement: Price edits apply to cost
Prices edited on the Providers page SHALL be used for cost on the Run page and tray tooltip from then on.

#### Scenario: Change price
- **WHEN** the user changes the output price of provider `gemini`
- **THEN** cost of directions using `gemini` keys is computed with the new price from then on

### Requirement: UI stays responsive
The UI SHALL never block on engine commands, network or audio; long operations SHALL show progress and can complete while the user keeps interacting.

#### Scenario: Slow key verification
- **WHEN** key verification takes 10 seconds because of the network
- **THEN** the window remains interactive and shows a progress indicator on the Keys page
