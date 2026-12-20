## ADDED Requirements

### Requirement: Profile create and direction commands
The CLI SHALL provide `lt profiles add <name>` (empty profile, through `create_profile`), `lt profiles add-direction <profile> <id> --input <input> --key <key>` with optional `--language <lang>` and `--output <output>` (appends an enabled direction; other options take their defaults), `lt profiles set <profile> <id>` with at least one of `--input`, `--language`, `--key`, `--output`, and `lt profiles remove-direction <profile> <id>`.

#### Scenario: Two directions without the editor
- **WHEN** the user runs `lt profiles add main`, then `lt profiles add-direction main video --input video_in --language ru --key free`, then `lt profiles add-direction main call --input call_in --language en --key free --output translated`
- **THEN** `lt profiles show main` lists directions `video` and `call` with the given fields and default options, and each command exited 0

#### Scenario: Language from my language
- **GIVEN** `lt config language ru` was run
- **WHEN** the user runs `lt profiles add-direction main tv --input video_in --key free`
- **THEN** direction `tv` has target `ru`

#### Scenario: Change one field
- **GIVEN** direction `video` of `main` has target `ru` and output `translated`
- **WHEN** the user runs `lt profiles set main video --language de`
- **THEN** `video` has target `de` and still output `translated`

### Requirement: Direction command errors
The direction commands SHALL read the profile, change it and save it through `update_profile`, so the engine validation applies. Fields not given keep their values on `set`. A duplicate profile name, an unknown profile, a duplicate or unknown direction id, or an invalid profile SHALL exit 1 with the error; a profile running in another process SHALL exit 3.

#### Scenario: Duplicate direction id
- **WHEN** the user runs `lt profiles add-direction main video ...` and `main` already has direction `video`
- **THEN** the command exits 1 naming `video`, and the profile is unchanged

#### Scenario: Invalid direction
- **WHEN** the user runs `lt profiles add-direction main x --input video_in --language ru --key missing`
- **THEN** the command exits 1 with the engine error naming direction `x` and key `missing`, and the profile is unchanged

#### Scenario: Profile running in another process
- **GIVEN** the tray runs profile `main`
- **WHEN** the user runs `lt profiles set main video --language de`
- **THEN** the command exits 3 naming profile `main` and the owning process

### Requirement: My language command
The CLI SHALL provide `lt config language`, which prints the configured `language` or that none is set, and `lt config language <code>`, which sets it through `set_settings`.

#### Scenario: Set and show
- **WHEN** the user runs `lt config language ru`, then `lt config language`
- **THEN** the second command prints `ru`

## MODIFIED Requirements

### Requirement: Profile and config commands
The CLI SHALL provide `lt profiles list`, `lt profiles show <name>`, `lt profiles rename <old> <new>`, `lt profiles delete <name>` and `lt config edit`, which opens an exported draft copy in `$EDITOR` and applies it through the engine when the editor closes. When there are no profiles, `lt profiles list` and `lt run` SHALL point to `lt profiles add`.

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
- **THEN** the CLI prints that there are no profiles and to create one with `lt profiles add`

### Requirement: Ad-hoc run without profile
The CLI SHALL let the user run one direction without saving a profile: `lt run --input <endpoint> --key <name> [--language <lang>] [--output <endpoint>] [--voice V] [--speed S] [--echo]`; `--key` is required, `--language` defaults as for a new direction (My language), and the last profile is not changed. The flags SHALL be named like the direction fields `input`, `target_language` and `output`, as on `lt profiles add-direction`.

#### Scenario: Quick run
- **WHEN** the user runs `lt run --input video_in --language ru --key free`
- **THEN** translation starts with defaults for omitted options and no profile is saved
