# Spec Delta

## ADDED Requirements

### Requirement: Application step
Where applications are supported and virtual devices are not, the wizard SHALL have a step that asks which application to translate, with a list that can be refreshed and nothing about devices. It SHALL NOT offer to translate the user's speech, and its end SHALL NOT ask to change anything in the player.

#### Scenario: Application not started yet
- **WHEN** the list does not have the wanted application
- **THEN** the step says to start it and offers to search again

### Requirement: Permission in the wizard
Before the system asks for the recording of system audio, the wizard SHALL say why it is needed. When it is denied, the wizard SHALL say so, offer to open the page of System Settings and to check again, and let the user finish without it.

#### Scenario: Denied, then allowed
- **GIVEN** the user denied the request of the system
- **WHEN** they allow the recording in System Settings and check again
- **THEN** the wizard goes on, or says that the app has to be opened again when the system requires it
