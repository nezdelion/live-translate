# Spec Delta

## Purpose

Keeps the translator available from the system tray so the user can start, switch and stop translation profiles in a couple of clicks and see the current state at a glance.

## ADDED Requirements

### Requirement: Tray icon with state
The app SHALL show a tray icon reflecting the most important direction state, by priority: error > degraded (reconnecting / source or output unavailable) > translating > starting > idle > stopped, using five icons (stopped, idle - also for starting, translating, degraded, error). State changes SHALL be shown immediately.

#### Scenario: Translating
- **WHEN** a session of the running profile is open and no direction is in error or degraded state
- **THEN** the tray icon shows the translating state

#### Scenario: Duplex with one direction reconnecting
- **WHEN** direction A is translating and direction B is reconnecting
- **THEN** the icon shows the degraded state

#### Scenario: Fatal error
- **WHEN** the running profile stops on an invalid key
- **THEN** the icon shows the error state until the user starts a profile or opens settings

### Requirement: Tray tooltip
The tooltip SHALL show the profile name, the state of the icon (direction A wins ties) and the estimated run cost (paid directions summed; `+ free tier (data may be used by the provider)` when a direction uses a free key), `stopped` when nothing runs, or the last start or fatal error until the next start or opening settings. The cost SHALL be refreshed at most every 5 seconds.

#### Scenario: Tooltip while translating
- **WHEN** profile `video` translates with a paid key
- **THEN** the tooltip shows `video - translating - ~$<cost>`

#### Scenario: Tooltip after a failed start
- **WHEN** starting a profile from the tray fails
- **THEN** the tooltip shows that profile (when known) and the error until the next start or opening settings

### Requirement: Tray menu
The tray menu SHALL list all profiles with the running one marked, plus Stop, Settings, About and Quit. Choosing a profile SHALL start it, or switch to it if another profile runs; choosing the running profile SHALL do nothing.

#### Scenario: Switch from menu
- **GIVEN** profile `video` is running
- **WHEN** the user picks `call` in the tray menu
- **THEN** `video` stops, `call` starts, and the menu marks `call` as running

#### Scenario: Failed switch
- **GIVEN** profile `video` is running
- **WHEN** the user picks `call` and `call` fails to start
- **THEN** no profile is marked as running and the reason is shown in the tooltip and on the Run page

#### Scenario: Menu reflects config changes
- **WHEN** a profile is added or renamed in settings
- **THEN** the tray menu shows the change without restarting the app

#### Scenario: No profiles
- **WHEN** no profiles exist
- **THEN** the menu shows a disabled "No profiles" item and "Settings..." opens the profiles page

#### Scenario: Profiles cannot be read
- **WHEN** loading the profile list fails
- **THEN** the menu shows a disabled "Config error - open settings" item instead of profiles; failures of other lists (devices, keys) do not affect the menu

### Requirement: Ordered run control
Start, switch and Stop from the tray menu, the settings window and auto-start SHALL take effect in the order the user issued them, and Stop SHALL not wait for a pending start.

#### Scenario: Stop while preparing
- **WHEN** the user picks a profile and chooses Stop before the run has started
- **THEN** the profile does not start later and the menu marks no profile as running

#### Scenario: Stop after the run started
- **WHEN** the user chooses Stop while the profile is starting its session
- **THEN** the run stops and its final usage is shown on the Run page

### Requirement: Hide to tray
While the tray is available, closing the settings window SHALL hide it while translation keeps running, and only Quit SHALL exit the app.

#### Scenario: Close window
- **WHEN** the user closes the settings window while a profile runs
- **THEN** the window disappears, translation continues, and the tray icon stays

### Requirement: Fallback without tray host
When the desktop has no tray host (for example GNOME without the AppIndicator extension) or the tray cannot be registered, the app SHALL open the settings window at start with a notice that the tray is unavailable, and closing that window SHALL quit like Quit. If the tray host disappears while the window is hidden, the app SHALL show the window with that notice; host loss is detected when the StatusNotifier watcher goes away (a host unregistering while the watcher stays is not detected).

#### Scenario: Tray host lost while hidden
- **WHEN** the window is hidden and the StatusNotifier watcher together with its host goes away
- **THEN** the settings window appears with the tray-unavailable notice, and closing it quits the app

#### Scenario: GNOME without extension
- **WHEN** the app starts and no StatusNotifier host is registered
- **THEN** the settings window opens with a notice explaining how to enable tray icons, and closing it quits the app after stopping translation

### Requirement: Single instance
Only one instance SHALL run per user; launching the app again SHALL make the running instance show its settings window (un-minimized, focused where the compositor allows) and exit. Ownership SHALL be decided by a lock in a fixed per-user directory held for the instance's lifetime.

#### Scenario: Second launch
- **WHEN** the user starts the app while it is already running and responsive
- **THEN** the existing instance shows its settings window, acknowledges the request, and the new process exits with code 0 within 2 seconds

#### Scenario: Simultaneous launches
- **WHEN** two launches start at the same time with no instance running
- **THEN** exactly one process becomes the instance; the other exits with code 0 after the instance acknowledged, or non-zero if it did not within 2 seconds

#### Scenario: Leftover socket after a crash
- **WHEN** the previous instance was killed and its socket file remains
- **THEN** the next launch becomes the instance

#### Scenario: Running instance does not answer
- **WHEN** a running instance holds the lock but does not acknowledge within 2 seconds
- **THEN** the new process prints the reason and exits with a non-zero code

### Requirement: Quit
Quit SHALL shut the engine down (sessions closed, sessions that do not close in time abandoned as the engine API defines), write the final usage of the run to the app log, and exit within 3 seconds, even if a session close or a key verification hangs.

#### Scenario: Quit while translating
- **WHEN** the user chooses Quit while translating
- **THEN** sessions close, the final usage is in the app log, and the process exits within 3 seconds

#### Scenario: Quit with a hanging session close
- **WHEN** the user chooses Quit and a session close does not complete
- **THEN** the process still exits within 3 seconds and the log notes the abandoned work

### Requirement: Launch at login
The app SHALL offer a "Launch at login" option that registers or removes the platform's per-user autostart entry; on Linux the option is on when the entry exists and is not disabled (`Hidden=true` or `X-GNOME-Autostart-enabled=false`).

#### Scenario: Enable autostart
- **WHEN** the user enables "Launch at login" on Linux
- **THEN** a desktop entry for the app exists in `$XDG_CONFIG_HOME/autostart/` (default `~/.config/autostart/`) whose `Exec` starts this executable (also from a path with spaces), and it is removed when the option is disabled

#### Scenario: Install desktop files
- **WHEN** the user runs `live-translate --install-desktop`
- **THEN** the desktop file and icon are written under `$XDG_DATA_HOME` (default `~/.local/share`) and the command exits 0 without starting the UI or translation

### Requirement: Error notifications
While the settings window is hidden, the app SHALL show one desktop notification per failed run for a fatal run outcome or a failed start not requested from the window, at most one per error kind (key, provider, start) per minute. Recoverable source or output loss, a cancelled start and auto-start without a last profile SHALL not notify.

#### Scenario: Invalid key while hidden
- **WHEN** a profile stops on an invalid key and the window is hidden
- **THEN** one desktop notification names the profile and key and clicking it opens settings on the keys page

#### Scenario: Repeated errors within a minute
- **WHEN** two key errors occur within 60 seconds while the window is hidden
- **THEN** only the first produces a notification

#### Scenario: Device lost during a run
- **WHEN** the source device of a running direction disappears and later returns
- **THEN** the tray shows the degraded state and no notification is shown

### Requirement: Notification routing
Clicking a notification or its "Open settings" action, where the notification server supports actions, SHALL open settings on the page for its kind: Keys for invalid key or permission denied, Providers for model, configuration or unsupported errors, Run for start failures. An unavailable notification service SHALL not block the app; the error stays visible in the app.

#### Scenario: Provider error notification
- **WHEN** a hidden run stops on a model configuration error and the user clicks the notification
- **THEN** settings open on the Providers page
