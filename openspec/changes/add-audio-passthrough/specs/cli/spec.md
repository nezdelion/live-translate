## ADDED Requirements

### Requirement: Passthrough command
The CLI SHALL provide `lt devices passthrough <id> <endpoint>|off [--volume <percent>]`, where percent is 0-100 of amplitude; omitted `--volume` keeps the current value (or the default for a new passthrough), and `off` takes no `--volume`. Exit codes follow the CLI exit code rules (2 usage, 3 when another process's run uses the device).

#### Scenario: Set passthrough
- **WHEN** the user runs `lt devices passthrough lt_listen alsa_output.usb-headset --volume 20`
- **THEN** the loopback exists, the config has the target and `original_volume = 0.2`, and the command exits 0

#### Scenario: Repeated command
- **WHEN** the same command runs a second time
- **THEN** it exits 0, the config and persistence file are byte-identical, and there is still one loopback

#### Scenario: Off with volume
- **WHEN** the user runs `lt devices passthrough lt_listen off --volume 20`
- **THEN** the command exits 2 as a usage error and nothing changes

#### Scenario: Volume out of range
- **WHEN** the user runs `lt devices passthrough lt_listen H --volume 150`
- **THEN** the command exits 2 and nothing changes

### Requirement: Repeated passthrough command
Repeating a passthrough command with the same values, and `off` on a device without passthrough, SHALL succeed and change nothing when config, graph and persistence file already match, and otherwise repair them.

#### Scenario: Off twice
- **WHEN** `lt devices passthrough lt_listen off` runs twice
- **THEN** both exit 0, no loopback for `lt_listen` exists, and the config has neither field

### Requirement: Passthrough in device list
`lt devices list` SHALL show for each device its passthrough target, original volume, current volume (or unknown) and link state (linked, waiting, missing).

#### Scenario: Headphones not connected
- **GIVEN** speaker `lt_listen` with passthrough to absent headphones
- **WHEN** the user runs `lt devices list`
- **THEN** its row shows the target as waiting

### Requirement: Check one key command
`lt keys check <name>` SHALL check only that key, print one result line for it followed by its warnings, and exit 0 when it is valid and 1 otherwise, an unknown name included; `lt keys check` without a name keeps checking all keys.

#### Scenario: One key
- **WHEN** the user runs `lt keys check paid`
- **THEN** only `paid` is verified with its provider and one result line names it

#### Scenario: Unknown key
- **WHEN** the user runs `lt keys check nope`
- **THEN** it prints that the key is not found, makes no connection and exits 1
