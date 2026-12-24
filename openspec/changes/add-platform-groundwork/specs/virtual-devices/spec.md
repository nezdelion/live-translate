# Spec Delta

## ADDED Requirements

### Requirement: Platform without virtual devices
The device backend SHALL say whether the platform can create virtual devices. Where it cannot, creating one SHALL fail with that reason and leave the config unchanged, the window SHALL NOT offer it or open the wizard, and `lt setup` SHALL exit 1 before its first question, naming the commands that set up a direction by hand. The start of the app and of `lt run` SHALL NOT report a problem because of the missing feature.

#### Scenario: Speaker on macOS
- **WHEN** the user runs `lt devices add-speaker tv` on macOS
- **THEN** it exits 1 saying that virtual devices are not supported on this system, and the config is unchanged

#### Scenario: Linux
- **WHEN** the same command runs on Linux
- **THEN** the device is created as before

#### Scenario: First start of the window
- **GIVEN** a system without virtual devices and an empty config
- **WHEN** the app starts
- **THEN** the window shows how to add a key, a profile and a direction by hand, without a wizard and without a warning

### Requirement: Any input in the window
The row of a direction SHALL treat its input as present when an endpoint with its name exists, whether or not live-translate manages it.

#### Scenario: Cable of another program
- **GIVEN** a direction captures a sink that live-translate does not manage
- **WHEN** the sink exists
- **THEN** the row does not call it missing
