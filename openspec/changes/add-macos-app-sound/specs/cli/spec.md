# Spec Delta

## ADDED Requirements

### Requirement: Application in the setup command
Where applications are supported and virtual devices are not, `lt setup` SHALL ask which application to translate, offering the list with the one that plays now as the default, SHALL NOT ask about translating the user's speech, and SHALL end without telling the user to change the output of the player.

#### Scenario: Setup on macOS
- **GIVEN** macOS 14.2 or later and a video playing in Chrome
- **WHEN** the user runs `lt setup` and accepts the defaults
- **THEN** `main` translates the sound of Chrome into the default output

### Requirement: Application device commands
`lt devices add-app <application>` SHALL add an application by its identifier or its exact name in the list, and `lt devices list` SHALL show application devices with the application and whether it plays. The other device commands SHALL work with them, except `persist`, which is refused.

#### Scenario: Add by name
- **WHEN** the user runs `lt devices add-app "Google Chrome"`
- **THEN** device `app_com.google.Chrome` is in the config and nothing changes in the system
