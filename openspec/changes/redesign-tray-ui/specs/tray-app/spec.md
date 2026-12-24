# Spec Delta

## Purpose

Keeps the translator running without a window and reachable from the system tray.

## ADDED Requirements

### Requirement: Tray icon
The app SHALL show a tray icon with three states: stopped, working, and needs attention (a row with an error, a missing device or no answer, or an untranslated voice warning during a run). The tooltip SHALL name the profile and the state.

#### Scenario: One row fails
- **WHEN** row "TV" gets an error while the call keeps running
- **THEN** the icon shows that attention is needed

### Requirement: Tray menu
The menu SHALL have Open, Start or Stop of the active profile, and Quit.

#### Scenario: Start from the tray
- **WHEN** the user picks Start with the window hidden
- **THEN** the active profile starts and the icon shows working

### Requirement: Passthrough restore at start
At start, before any profile starts, the app SHALL restore passthrough volumes through the engine; a failure SHALL be shown as a warning and not stop the app.

#### Scenario: Crash left the microphone silent
- **GIVEN** an earlier run crashed with the microphone passthrough at 0%
- **WHEN** the app starts and no other process runs a profile
- **THEN** the passthrough is back at 100%

### Requirement: Window at start
Starting the app SHALL show the window. Launch at login SHALL start it with `--hidden`, which leaves the window hidden when a tray host is present and nothing needs to be set up.

#### Scenario: Started from the menu
- **WHEN** the user starts the app and no instance runs
- **THEN** the window is shown

#### Scenario: Launched at login
- **WHEN** the session starts the app with `--hidden` and a tray host is present
- **THEN** only the tray icon appears

### Requirement: Hide to tray
Closing the window SHALL hide it and keep translation running. Without a tray host, at start or when it disappears later, the window SHALL be shown with a notice, and closing it SHALL quit the app.

#### Scenario: Close the window
- **WHEN** the user closes the window during a run with a tray host present
- **THEN** translation continues and the icon stays

#### Scenario: Tray host disappears
- **WHEN** the tray host goes away while the window is hidden
- **THEN** the window is shown with the notice

### Requirement: Single instance
Only one instance SHALL run per user session. A second start SHALL ask the first to show its window and exit with code 0.

#### Scenario: Second start
- **WHEN** the user starts the app again while the window is hidden
- **THEN** the first instance shows its window and the second process exits with code 0

### Requirement: Quit
Quit SHALL stop the run and exit within 3 seconds, logging work that did not finish in time.

#### Scenario: Hanging provider
- **WHEN** the user quits while a session does not close
- **THEN** the process exits within 3 seconds

### Requirement: Notifications
While the window is hidden, the app SHALL notify when a row stops with an error, when the untranslated voice warning appears during a run, and when the audio server is lost, at most once per kind and row per minute. Clicking SHALL open the window.

#### Scenario: Voice without translation
- **WHEN** the untranslated voice warning appears during a run with the window hidden
- **THEN** one notification names the application that gets the voice
