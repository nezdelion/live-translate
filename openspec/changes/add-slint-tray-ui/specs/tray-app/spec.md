# Spec Delta

## Purpose

Keeps the translator available from the system tray so the user can start, switch and stop translation profiles in a couple of clicks and see the current state at a glance.

## ADDED Requirements

### Requirement: Tray icon with state
The app SHALL show a tray icon reflecting the most important direction state, by priority: error > reconnecting / source or output unavailable > translating > starting > idle > stopped. The tooltip SHALL show the profile name, that state and the estimated run cost (paid directions summed; `+ free tier (data may be used by the provider)` when a direction uses a free key), or `stopped`.

#### Scenario: Translating
- **WHEN** a session of the running profile is open
- **THEN** the tray icon shows the translating state and the tooltip shows `<profile> - translating - ~$<cost>`

#### Scenario: Duplex with one direction reconnecting
- **WHEN** direction A is translating and direction B is reconnecting
- **THEN** the icon shows the reconnecting state

#### Scenario: Fatal error
- **WHEN** the running profile stops on an invalid key
- **THEN** the icon shows the error state until the user starts a profile or opens settings

### Requirement: Tray menu
The tray menu SHALL list all profiles with the running one marked, plus Stop, Settings, About and Quit. Choosing a profile SHALL start it, or switch to it if another profile runs.

#### Scenario: Switch from menu
- **GIVEN** profile `video` is running
- **WHEN** the user picks `call` in the tray menu
- **THEN** `video` stops, `call` starts, and the menu marks `call` as running

#### Scenario: Menu reflects config changes
- **WHEN** a profile is added or renamed in settings
- **THEN** the tray menu shows the change without restarting the app

#### Scenario: No profiles
- **WHEN** no profiles exist
- **THEN** the menu shows a disabled "No profiles" item and "Settings..." opens the profiles page

### Requirement: Hide to tray
Closing the settings window SHALL hide it while translation keeps running; only Quit SHALL exit the app.

#### Scenario: Close window
- **WHEN** the user closes the settings window while a profile runs
- **THEN** the window disappears, translation continues, and the tray icon stays

### Requirement: Fallback without tray host
When the desktop has no tray host (for example GNOME without the AppIndicator extension), the app SHALL open the settings window at start, show a notice that the tray is unavailable, and exit when that window is closed.

#### Scenario: GNOME without extension
- **WHEN** the app starts and no StatusNotifier host is registered
- **THEN** the settings window opens with a notice explaining how to enable tray icons, and closing it quits the app after stopping translation

### Requirement: Single instance
Only one instance SHALL run per user session; launching the app again SHALL bring the running instance's settings window to front and exit.

#### Scenario: Second launch
- **WHEN** the user starts the app while it is already running
- **THEN** the existing instance shows its settings window and the new process exits with code 0

### Requirement: Quit
Quit SHALL stop the running profile gracefully (sessions closed, usage summary recorded) and exit within 3 seconds.

#### Scenario: Quit while translating
- **WHEN** the user chooses Quit while translating
- **THEN** sessions close and the process exits within 3 seconds

### Requirement: Launch at login
The app SHALL offer a "Launch at login" option that registers or removes the platform's per-user autostart entry.

#### Scenario: Enable autostart
- **WHEN** the user enables "Launch at login" on Linux
- **THEN** a desktop entry for the app exists in `~/.config/autostart/` and is removed when the option is disabled

### Requirement: Error notifications
When the settings window is hidden, the app SHALL show a desktop notification for fatal errors (invalid key, missing device, audio server unavailable), at most one per error kind per minute.

#### Scenario: Invalid key while hidden
- **WHEN** a profile stops on an invalid key and the window is hidden
- **THEN** one desktop notification names the profile and key and clicking it opens settings on the keys page
