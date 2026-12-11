# Spec Delta

## Purpose

Command-line frontend `lt` for scripting, testing and headless use, built only on the engine API.

## ADDED Requirements

### Requirement: Exit codes
The CLI SHALL exit 0 on success or user stop, 1 on runtime or fatal errors, 2 on invalid usage, and 3 when another process already runs a profile, printing errors to stderr.

#### Scenario: Engine error
- **WHEN** a device command fails
- **THEN** the CLI prints the engine's error message to stderr and exits 1

### Requirement: Device commands
The CLI SHALL provide `lt devices list`, `lt devices add-sink <id> [--description D] [--persist]`, `lt devices add-mic <id> [--description D] [--persist]`, `lt devices persist <id> on|off` and `lt devices remove <id>`.

#### Scenario: Add sink
- **WHEN** the user runs `lt devices add-sink video_in --description Video-In --persist`
- **THEN** the sink is created, marked persistent, and the command exits 0

### Requirement: Provider commands
The CLI SHALL provide `lt providers list` (id, kind, endpoints, model, prices, availability) and `lt providers show <id>` (adds declared capabilities). Providers are edited through `lt config edit`.

#### Scenario: List providers
- **WHEN** the user runs `lt providers list` on a fresh config
- **THEN** it shows provider `gemini`, kind `gemini-live`, default endpoint, model `gemini-4-live-translate` and its prices

### Requirement: Key commands
The CLI SHALL provide `lt keys list`, `lt keys add <name> --tier paid|free [--provider <id>] [--env <VAR>] [--replace]` (default provider `gemini`; `--env` sets the fallback variable) reading the value from a hidden terminal prompt or stdin (never from an argument), `lt keys set-env <name> <VAR>|--none`, `lt keys approve <name>` (after a provider endpoint change), `lt keys remove <name>` and `lt keys check`.

#### Scenario: Value not in argv
- **WHEN** the user runs `lt keys add work --tier paid`
- **THEN** key `work` is added to provider `gemini` with the value read from a hidden prompt (or stdin if not a terminal); no argument accepts a value

### Requirement: Profile and config commands
The CLI SHALL provide `lt profiles list`, `lt profiles show <name>`, `lt profiles rename <old> <new>`, `lt profiles delete <name>` and `lt config edit`, which opens an exported draft copy in `$EDITOR` and applies it through the engine when the editor closes.

#### Scenario: Invalid edit
- **WHEN** the user saves an invalid draft in the editor
- **THEN** the CLI prints the validation errors and offers to reopen the draft; the config file is unchanged

#### Scenario: Edit cancelled
- **WHEN** the user closes the editor without saving or answers "no" to reopening
- **THEN** the config file is unchanged and the draft file is deleted

#### Scenario: Config changed meanwhile
- **WHEN** another process changes the config while the draft is open
- **THEN** applying is rejected, the config keeps the other change, and the CLI prints the draft path so the edits are not lost

### Requirement: Run command
The CLI SHALL provide `lt run [<profile>]` that starts the profile (default: last profile), prints state changes and transcripts with timestamps and direction labels, and on Ctrl+C stops gracefully and prints the usage summary. The CLI SHALL never auto-start a profile in other commands.

#### Scenario: Run and stop
- **WHEN** the user runs `lt run video`, speaks, then presses Ctrl+C
- **THEN** transcripts are printed as `[HH:MM:SS] A heard: ...` / `A said: ...`, and on Ctrl+C a usage summary is printed and the exit code is 0

#### Scenario: Fatal error
- **WHEN** the profile stops because of an invalid key
- **THEN** the CLI prints the error and the usage summary and exits 1

#### Scenario: No default profile
- **WHEN** the user runs `lt run` and no last profile exists
- **THEN** the CLI prints "no default profile" with the list of profiles and exits 2

### Requirement: Ad-hoc run without profile
The CLI SHALL let the user run one direction without saving a profile: `lt run --from <source> --to <lang> --key <name> [--out <endpoint>] [--voice V] [--speed S] [--echo]`; `--key` is required, and the last profile is not changed.

#### Scenario: Quick run
- **WHEN** the user runs `lt run --from video_in --to ru --key free`
- **THEN** translation starts with defaults for omitted options and no profile is saved
