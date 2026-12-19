## MODIFIED Requirements

### Requirement: Provider, key and device key names
A provider SHALL use only `kind`, `session_endpoint`, `rest_endpoint`, `model`, `price_input_per_min`, `price_output_per_min`; a key entry `provider`, `tier`, `env_var`; a managed device `id`, `kind` (`speaker` or `mic`), `description`, `persist`, `passthrough`, `original_volume`. Anything else SHALL fail loading naming file and line.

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
