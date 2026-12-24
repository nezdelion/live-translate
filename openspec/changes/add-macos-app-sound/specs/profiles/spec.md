# Spec Delta

## MODIFIED Requirements

### Requirement: Provider, key and device key names
A provider SHALL use only `kind`, `session_endpoint`, `rest_endpoint`, `model`, `price_input_per_min`, `price_output_per_min`; a key entry `provider`, `tier`, `env_var`; a managed device `id`, `kind` (`speaker`, `mic` or `app`), `app`, `description`, `persist`, `passthrough`, `original_volume`. Anything else SHALL fail loading naming file and line.

#### Scenario: Earlier provider key
- **WHEN** a provider in the config file sets `price_in = 0.005`
- **THEN** loading fails with an unknown-field error naming `price_in`, the file path and the line

#### Scenario: Earlier device kind
- **WHEN** a device in the config file has `kind = "sink"`
- **THEN** loading fails naming the invalid value, the file path and the line

#### Scenario: Device with passthrough round trip
- **WHEN** `lt devices passthrough lt_speak alsa_input.usb --volume 5` saves the config and a new process loads it
- **THEN** it loads with the same target and original volume 0.05

#### Scenario: Misspelled passthrough field
- **WHEN** a device in the config file sets `pasthrough = "H"`
- **THEN** loading fails with an unknown-field error naming `pasthrough`, the file path and the line

## ADDED Requirements

### Requirement: Application device in the config
A device of kind `app` SHALL have a non-empty `app`, the identifier of the application, and SHALL NOT have `persist = true`; other kinds SHALL NOT have `app`. Its `original_volume` SHALL default to 0.15 and its `passthrough` SHALL be a sink. Validation SHALL refuse two devices with the same `app` and a direction that plays into an application device. The feedback check SHALL follow its `passthrough` like that of a speaker.

#### Scenario: Application as output
- **WHEN** a direction has application device `app_us.zoom.xos` as its output
- **THEN** validation fails naming the direction and the device

#### Scenario: Same application twice
- **WHEN** two devices have `app = "com.google.Chrome"`
- **THEN** validation fails naming both

#### Scenario: Config of an earlier version
- **WHEN** a config without application devices is loaded
- **THEN** it loads unchanged
