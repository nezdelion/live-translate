# Spec Delta

## Purpose

One screen that shows what is translated where, whether it works, and if not what to do.

## ADDED Requirements

### Requirement: Rows
The window SHALL show the directions of the active profile as rows in config order with a caption, the route by device descriptions, the language, an on/off switch and the state. The caption SHALL be "I hear" for `lt_listen`, the name of the device for another LT speaker, "They hear me" for an LT microphone as output, else "Translation". An output that is not set SHALL read "System output".

#### Scenario: Call and TV at once
- **GIVEN** `main` has `listen`, `speak` and `listen_2` from "LT · TV"
- **WHEN** the window opens
- **THEN** it shows rows "I hear", "They hear me" and "TV", each with its language and state

### Requirement: Compact rows
The main page SHALL fit a width of 336 logical pixels. A row SHALL show in one line the arrow that opens its options, the icon of the source, the caption, the language and the switch, and below the caption the route, always, also while translating. The caption and the route SHALL wrap when they do not fit. Only a hint, an action or an error SHALL add lines below the route. The arrow, the caption and the route SHALL open and close the options, and at most one row SHALL be open. The options SHALL take one line each with the label before the control, show the last phrase, and end with "Remove translation" and "Done".

#### Scenario: Three translations
- **WHEN** three rows are ready to start
- **THEN** the page is 336×293 without the title bar and shows all three without scrolling

#### Scenario: Row in trouble
- **WHEN** the key of a row is rejected
- **THEN** the hint and its button are below the route of that row, and the other rows keep their height

### Requirement: Active profile
The active profile SHALL be the running one, else the last one, else the first in the config. A profile picker SHALL be shown only when there are several. Picking a profile SHALL switch the run to it when one is active, and otherwise only show it.

#### Scenario: Switch while running
- **GIVEN** `main` runs
- **WHEN** the user picks `work`
- **THEN** `main` stops, `work` starts and its rows are shown

### Requirement: Start and stop
The window SHALL have one Start/Stop button for the profile. When every row is off, Start SHALL be disabled with the hint to switch a row on. When another process runs translation, the window SHALL say so and not offer Start.

#### Scenario: Running in a terminal
- **GIVEN** `lt run` runs `main` in a terminal
- **WHEN** the user presses Start
- **THEN** the window says that translation runs in another process

### Requirement: Row edits
The language and the switch SHALL be on the row; the user's device, the key with its tier, the original volume and "Remove" SHALL be in the options of the row. A change SHALL be saved at once without interrupting other rows. A refused change SHALL restore the old value and show why; a saved change that fails to start SHALL stay, with the error as the state.

#### Scenario: Change language while running
- **GIVEN** `listen` and `speak` run
- **WHEN** the user changes the language of `speak`
- **THEN** only `speak` restarts

#### Scenario: Key without value
- **WHEN** the user switches row "TV" to a key that has no value
- **THEN** the row keeps the key and shows that it has no value, and other rows keep running

### Requirement: Original follows the device
When a row's output or microphone changes, and when a profile starts from the app, the passthrough of the row's LT device SHALL move to the same real device, if passthrough is on. A failure SHALL be shown on the row.

#### Scenario: Change headphones
- **GIVEN** `lt_listen` plays the original into the speakers
- **WHEN** the user switches row "I hear" to the headphones
- **THEN** both the translation and the original play into the headphones

### Requirement: Original volume
The options of a row SHALL have a switch for the original under the translation when the row has an LT device, and in the same line, while it is on, a slider with the percentage. Neither SHALL restart the translation. For a microphone the switch SHALL say that others hear the user's own voice.

#### Scenario: Louder original
- **WHEN** the user moves the slider of row "I hear" to 30% while translating
- **THEN** the device's original volume becomes 30% and the direction is not restarted

#### Scenario: Original off
- **WHEN** the user switches the original of row "I hear" off while translating
- **THEN** the device's passthrough is removed and the direction is not restarted

### Requirement: Row state
Each row SHALL show one state by the priority in design.md, and in a non-working state one action or hint for that cause. While translating it SHALL show the last translated phrase of the run.

#### Scenario: Nothing connected
- **WHEN** no application plays into "LT · TV" during a run
- **THEN** row "TV" says to pick "LT · TV" as the output in the player

#### Scenario: Rejected key
- **WHEN** the key of row "TV" is rejected during a run
- **THEN** the row shows it with an action that opens the keys, and other rows keep running

#### Scenario: No answer without passthrough
- **WHEN** the provider stops answering and the LT device has no passthrough
- **THEN** the row does not say that the original is playing

#### Scenario: Error after the run ended
- **WHEN** the run ends because its only row failed
- **THEN** the row keeps showing the error until the next start

### Requirement: State icons
The icon of a row SHALL tell its source: an application, headphones or a microphone. Its color SHALL tell the state: switched off, ready, working, busy or in trouble; while a change is saved another icon SHALL replace it. The words SHALL be in a tooltip and for screen readers. A state that needs the user, and a lost connection, SHALL be in words below the route.

#### Scenario: Working row
- **WHEN** row "I hear" translates
- **THEN** its icon is green, and pointing at it shows "Translating"

#### Scenario: Stopped row
- **WHEN** nothing runs and row "I hear" is on
- **THEN** its icon is blue, and pointing at it shows "Ready to start"

### Requirement: Language choice
On a row the language SHALL be shown by its code, with the name in a tooltip and for screen readers; elsewhere by its name. The list of languages SHALL show names and have a search field that takes the typing at once and leaves the names that contain the typed text. The arrows SHALL only move the mark, Enter or a click SHALL pick, and Escape SHALL close the list without a change.

#### Scenario: Find by typing
- **WHEN** the user opens the list of row "TV", types "ger" and presses Enter
- **THEN** row "TV" translates into German and shows "DE"

### Requirement: Untranslated voice warning
While an application records from an LT microphone whose passthrough is linked with volume above 0, the window SHALL show at the top that this application gets the user's voice without translation, naming the application. The warning SHALL stay visible in the wizard, settings and other screens of the window.

#### Scenario: Translation lost in a call
- **GIVEN** Zoom records from `lt_speak` with passthrough on
- **WHEN** the translation of the microphone is lost and the original volume rises
- **THEN** the window says that Zoom gets the voice without translation

#### Scenario: Nobody records
- **WHEN** nothing runs and no application records from `lt_speak`
- **THEN** the warning is not shown

### Requirement: Microphone in use
While a direction from a source that is not an LT device captures, the window SHALL show that LT listens to the microphone, regardless of mute in the messenger, on every screen of the window.

#### Scenario: Row switched off
- **WHEN** the user switches off the only microphone row
- **THEN** the indication disappears

### Requirement: Add translation
"Add translation" SHALL ask what to translate (the sound of an application, or my voice when the profile does not translate it yet), then the language and the real device, and for an application a name. It SHALL create the LT device and the direction with the key of the first row, show the tier, and end with what to pick in the application. When the direction cannot be saved, a device created for it SHALL be removed.

#### Scenario: Add a TV while a call runs
- **GIVEN** `main` runs a call
- **WHEN** the user adds the sound of an application named "TV" to `de` into HDMI
- **THEN** a persistent speaker "LT · TV" exists, row "TV" runs, and the call was not interrupted

### Requirement: Remove a row
Removing a row SHALL ask for confirmation and remove its direction, and its LT speaker when no other direction uses it, except `lt_listen` and `lt_speak`, which stay.

#### Scenario: Remove the TV
- **WHEN** the user removes row "TV"
- **THEN** the direction and the speaker "LT · TV" are gone

### Requirement: Hint for applications
The window SHALL list on demand what to pick in the messenger or player for each LT device of the profile, and how to return to normal sound.

#### Scenario: Open the hint
- **WHEN** the user opens the hint for a call profile
- **THEN** it names "LT · App sound" as the speaker and "LT · Translated mic" as the microphone

### Requirement: Cost
During a run and after it the window SHALL show the sum of the engine's estimates for all directions, including removed ones, marked as an estimate, and nothing when it is zero.

#### Scenario: Removed row
- **WHEN** a row that cost $0.10 is removed during the run
- **THEN** the sum still includes it

### Requirement: Responsive window
The window SHALL stay interactive during engine commands, network and audio operations, and show progress where the operation was started.

#### Scenario: Slow key check
- **WHEN** a key check takes 10 seconds
- **THEN** other controls keep working meanwhile

### Requirement: Window size
On the main page the window SHALL be as high as the page needs, up to the height of the screen, and follow it when rows, options or messages change, until the user sizes the window; the rows SHALL scroll when they do not fit. The other pages SHALL have a size of their own, at least 640×480. The width of the main page and the size of the other pages SHALL be kept between openings and restarts.

#### Scenario: Settings and back
- **GIVEN** the main page is 336 wide
- **WHEN** the user opens the settings and returns
- **THEN** the settings are at least 640×480, and the main page has its former size
