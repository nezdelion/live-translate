## ADDED Requirements

### Requirement: Setup command
The CLI SHALL provide `lt setup` without options. It SHALL ask only for the key, my language, whether to translate my speech for others and, if so, the other side's language and the microphone; it SHALL then set everything up through the engine without naming devices, profiles or directions in the questions. An empty answer SHALL take the default shown in brackets, and an answer that is not valid SHALL be asked again with the reason. When input ends before all answers are given, it SHALL exit 1.

#### Scenario: Listening only
- **GIVEN** a fresh config and a default output "USB Headset"
- **WHEN** the user runs `lt setup`, chooses free, pastes a valid key, answers `ru`, and presses Enter for the speech question
- **THEN** profile `main` translates app sound to `ru` into "USB Headset", and no microphone was asked for or created

#### Scenario: Input ends
- **WHEN** the input of `lt setup` ends at the language question
- **THEN** it exits 1 and no device or profile is created

### Requirement: Setup key
The setup SHALL use a stored key that the provider accepts without asking, preferring the key of an existing `listen`. Otherwise it SHALL show `https://aistudio.google.com/apikey` and ask whether the key is free or paid, saying that with a free key the provider may use the audio and text to improve its products, and then for the value in a hidden prompt.

#### Scenario: Working key exists
- **GIVEN** key `paid` has a value the provider accepts
- **WHEN** the user runs `lt setup`
- **THEN** it says that key `paid` works and does not ask for a key

#### Scenario: Stored key without network
- **GIVEN** key `paid` has a value and the provider cannot be reached
- **WHEN** the user runs `lt setup`
- **THEN** it warns that key `paid` was not checked and uses it without asking for a key

### Requirement: Setup key check
The setup SHALL store and check the pasted key. A rejected value SHALL be asked for again. When the check fails without rejecting the key (network, quota, server or model failure), for the pasted or a stored key, the setup SHALL say that the key was not checked and continue with it. It SHALL NOT replace a key that waits for approval of a changed endpoint or cannot be read, and SHALL exit 1 saying what to do.

#### Scenario: Quota of the used key
- **GIVEN** `listen` uses key `free` with an exhausted quota, and key `paid` works
- **WHEN** the user runs `lt setup`
- **THEN** it warns that `free` was not checked and `listen` keeps `free`

#### Scenario: Key waiting for approval
- **GIVEN** the provider endpoint changed after key `paid` was stored
- **WHEN** the setup reaches a paid key
- **THEN** it exits 1 naming `lt keys approve paid`, and the stored value is kept

#### Scenario: Rejected key
- **WHEN** the user pastes a key the provider rejects, then a valid one
- **THEN** the rejection is printed, the prompt repeats and the setup continues with the valid key

#### Scenario: No network
- **WHEN** the check of the pasted key fails on the network
- **THEN** the setup warns that the key was not checked and continues

### Requirement: Setup directions without a key
When `main` has other enabled directions whose key has no value, the setup SHALL name them and offer to switch them to the chosen key, yes by default.

#### Scenario: Older direction with an empty key
- **GIVEN** `main` has direction `video` with key `free`, which has no value
- **WHEN** the setup ends with key `paid` and the user presses Enter at the offer
- **THEN** `video` uses `paid` and `main` starts

### Requirement: Setup languages
My language SHALL default to the configured `language`, else to the language of the system locale; the other side's language SHALL default to that of an existing `speak`, else `en`. Languages the provider does not support SHALL be rejected, without printing input too long for a code: it may be a key pasted at the wrong question.

#### Scenario: Unknown language
- **WHEN** the user answers `xx` for my language
- **THEN** the setup says that `xx` is not supported and asks again

### Requirement: Setup output and microphone
The output SHALL be the system default output, asked for by description only when it is unknown or is an LT device. The microphone SHALL be chosen by description from the sources that are not LT devices, and taken without asking when there is only one. With no output or no microphone to choose, the setup SHALL exit 1 saying so.

#### Scenario: Default output is an LT device
- **GIVEN** the default output is `lt_listen`
- **WHEN** the setup reaches the output
- **THEN** it lists the other outputs by description and asks for one

### Requirement: Setup again
When `main` already has direction `speak`, its state SHALL give the defaults of the speech question (yes when enabled), the other side's language and the microphone.

#### Scenario: Enter keeps the answers
- **GIVEN** a setup with speech translated from the second of two microphones to `de`
- **WHEN** the user runs `lt setup` again and answers every question with Enter
- **THEN** `main` is unchanged

### Requirement: Setup result
The setup SHALL end by printing the output of the translation, the speaker and, when speech is translated, the microphone to pick in the messenger or player by description, the advice to use headphones and, when speech is translated and passthrough of the microphone is on, that the other side hears the untranslated voice when translation fails. It SHALL then offer to start, yes by default, and run `main` like `lt run`.

#### Scenario: Start at the end
- **WHEN** the user presses Enter at the start question
- **THEN** `main` runs until Ctrl+C and the exit code is that of `lt run`

### Requirement: Run opens setup
`lt run` without arguments in a terminal SHALL open the setup when no direction of any profile has a key with a value or with a value that cannot be read now, and SHALL start `main` after it without asking. Outside a terminal it SHALL fail as before.

#### Scenario: First run
- **GIVEN** a fresh config
- **WHEN** the user runs `lt run` in a terminal
- **THEN** the setup questions appear, and after them `main` runs

#### Scenario: Script
- **GIVEN** a fresh config
- **WHEN** a script runs `lt run` without a terminal
- **THEN** it exits 2 with "no default profile" and the hint to run `lt setup`

## MODIFIED Requirements

### Requirement: Profile and config commands
The CLI SHALL provide `lt profiles list`, `lt profiles show <name>`, `lt profiles rename <old> <new>`, `lt profiles delete <name>` and `lt config edit`, which opens an exported draft copy in `$EDITOR` and applies it through the engine when the editor closes. When there are no profiles, `lt profiles list` and `lt run` SHALL point to `lt setup`.

#### Scenario: Invalid edit
- **WHEN** the user saves an invalid draft in the editor
- **THEN** the CLI prints the validation errors and offers to reopen the draft; the config file is unchanged

#### Scenario: Edit cancelled
- **WHEN** the user closes the editor without saving or answers "no" to reopening
- **THEN** the config file is unchanged and the draft file is deleted

#### Scenario: Config changed meanwhile
- **WHEN** another process changes the config while the draft is open
- **THEN** applying is rejected, the config keeps the other change, and the CLI prints the draft path so the edits are not lost

#### Scenario: No profiles yet
- **WHEN** the user runs `lt profiles list` with no profiles
- **THEN** the CLI prints that there are no profiles and to create one with `lt setup`
