# Spec Delta

## ADDED Requirements

### Requirement: Setup with an application
The setup operation SHALL accept an application as what to listen to. It SHALL then create or reuse the device of this application, with `passthrough` into the chosen output, and make it the input of `listen`; a new device SHALL be removed again when the setup fails. Without an application it SHALL use `lt_listen` as before.

#### Scenario: Two profiles
- **GIVEN** `main` listens to Chrome
- **WHEN** a frontend sets up `work` with Zoom
- **THEN** `main` still listens to Chrome and `work` to Zoom

#### Scenario: Same application again
- **WHEN** the setup of `work` also takes Chrome
- **THEN** both profiles use one device

### Requirement: Applications in the engine API
The engine SHALL give frontends the list of applications to choose from and the features of the platform, without a run.

#### Scenario: Linux
- **WHEN** a frontend asks for the features on Linux
- **THEN** virtual devices are supported and applications are not
