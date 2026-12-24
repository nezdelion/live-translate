# Spec Delta

## Purpose

Takes a user from an empty config to working translation without docs, with the questions of `lt setup` in a window.

## ADDED Requirements

### Requirement: Wizard start
The app SHALL open the wizard for profile `main` instead of the main window under the same rule by which `lt run` opens the setup. "Set up another profile" in settings SHALL open it for a new profile and ask its name first.

#### Scenario: First start
- **WHEN** the app starts with no config file
- **THEN** the wizard opens and asks no profile name

#### Scenario: Already set up in the terminal
- **GIVEN** the user finished `lt setup`
- **WHEN** the app starts
- **THEN** the main window shows the rows of `main`

#### Scenario: Secret store locked
- **GIVEN** `main` is set up and the secret store cannot be read
- **WHEN** the app starts
- **THEN** the main window opens and says that the keys cannot be read

#### Scenario: Name taken
- **WHEN** the user names the new profile `main` and `main` exists
- **THEN** the wizard says the name is taken and Next stays disabled

### Requirement: Wizard answers
The wizard SHALL save only the key before the last step; the last step SHALL call the engine setup operation once. When it fails, the wizard SHALL stay with the error, the answers and a retry.

#### Scenario: Closed halfway
- **WHEN** the user closes the wizard at the languages step
- **THEN** no device or profile is created

#### Scenario: Another profile
- **GIVEN** profile `main` exists
- **WHEN** the user sets up profile `work` with another output
- **THEN** `work` becomes the active profile, `main` is unchanged, and both use the same LT devices

### Requirement: Key step
The step SHALL show the stored key that `lt setup` would use, whether it is free or paid, and let the user continue or choose another stored key or paste a new one. Without a usable stored key it SHALL offer "Get key", opening `https://aistudio.google.com/apikey`, the choice of free or paid, and a field for pasting. For free it SHALL say that the provider may use audio and text to improve its products.

#### Scenario: Paid key found
- **GIVEN** the first working key is paid
- **WHEN** the key step opens
- **THEN** it shows that the key is paid before the user continues

### Requirement: Key check
A pasted key SHALL be stored and checked with progress shown. It SHALL replace only a key of that tier that has no value or was just rejected in this step; otherwise it SHALL become a new key next to the stored ones. Next SHALL stay disabled for a rejected key and for one that cannot be used, with the cause and, for a changed endpoint, its address and the action to approve it. When the check fails for another reason, the step SHALL say that the key was not checked and let the user continue.

#### Scenario: Working key kept
- **GIVEN** a paid key with a value is stored
- **WHEN** the user pastes another paid key
- **THEN** the pasted one is stored as a new key and used by this setup, and the first one is unchanged

#### Scenario: Rejected key
- **WHEN** the provider rejects the pasted key
- **THEN** the step shows the rejection and Next stays disabled

#### Scenario: No network
- **WHEN** the check cannot reach the provider
- **THEN** the step says that the key was not checked and Next is enabled

### Requirement: Address shown before sending
When the provider's endpoints are not its default ones, every field for pasting a key SHALL show next to it, before the key is sent, the addresses it goes to.

#### Scenario: Changed endpoint
- **GIVEN** the config points the provider to another address
- **WHEN** the user opens the key step or adds a key in settings
- **THEN** that address is shown at the field before anything is pasted

### Requirement: Languages step
The step SHALL ask my language and whether to translate my speech for others, and then the other side's language and the microphone. Languages SHALL come from the provider's list, with the defaults of `lt setup`. The only microphone SHALL be preselected; among several none is.

#### Scenario: Listening only
- **WHEN** the user does not translate their speech
- **THEN** no microphone is asked for and no direction `speak` is created

#### Scenario: No microphone
- **WHEN** the user wants their speech translated and no microphone is found
- **THEN** the step says so, offers to search again, and lets the user continue without it

### Requirement: Output step
The step SHALL ask where to play the translation, by description, with the system default output preselected unless it is an LT device. When there is no output or the audio server is unavailable, it SHALL say so and offer to search again.

#### Scenario: Default output is an LT device
- **WHEN** the default output is `lt_listen`
- **THEN** no output is preselected and Next stays disabled until the user picks one

### Requirement: Setup during a run
All profiles share the LT devices, so the setup SHALL stop a run of this app first, and the last step SHALL say so while one is active. The new profile SHALL become the shown one.

#### Scenario: Another profile during a call
- **GIVEN** `main` runs
- **WHEN** the user finishes setting up `work`
- **THEN** `main` is stopped before any device changes, and `work` is shown

### Requirement: Untranslated voice option
When speech is translated, the wizard SHALL show the option "If translation fails, the other side hears your voice without translation", checked by default or as passthrough of an existing `lt_speak` is, and pass the choice to the setup operation.

#### Scenario: Declined
- **WHEN** the user unchecks the option on the first setup
- **THEN** `lt_speak` is created without passthrough

### Requirement: Wizard end
After the setup the wizard SHALL show the speaker and microphone to pick in the messenger or player by description, the advice to use headphones, and Start. When the start fails or only some rows start, the main window SHALL open with the cause.

#### Scenario: Finish
- **WHEN** the user presses Start
- **THEN** the main window shows the profile running
