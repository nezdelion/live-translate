# Tasks

Branch `feat/tray-ui` from `feat/engine-passthrough`. Each group ends with fmt, clippy and unit tests green and is reviewed before the next.

## 1. Engine and CLI

- [x] 1.1 `Setup.profile`, `Speech.passthrough`, the key of `speak`; `lt setup` passes `main`; test every `engine-api` scenario
- [x] 1.2 Move to `lt-engine`: setup needed, stored key to use, key that takes a pasted value; the `lt-cli` setup tests pass unchanged except for new fields

## 2. App skeleton

- [x] 2.1 Crate `lt-ui-slint` in the workspace with instance, desktop, notifier, shutdown, UI state and tray backend from `feat/slint-tray-ui`, without their dependency on the old presenter; their tests pass; remove `openspec/changes/add-slint-tray-ui`; version 0.5.0
- [x] 2.2 An app that starts, shows an empty window and a tray icon, hides, quits, and handles a missing tray host; test the `tray-app` scenarios for instance, hide and quit

## 3. Presenter

- [x] 3.1 Sync: subscribe, snapshot, lag, run end, device poll; test with a paused clock
- [x] 3.2 Row model and state table, untranslated voice, microphone in use, cost, tray icon; table test over the states
- [x] 3.3 Commands: start, stop, switch profile, row edits, original follows the device; test accepted, refused and saved-but-not-started
- [x] 3.4 Add translation, remove row, delete profile with their devices; test every scenario
- [x] 3.5 Wizard; test every `setup-wizard` scenario
- [x] 3.6 Keys, start behavior, notifications, passthrough restore before start; test every scenario

## 4. Views

- [x] 4.1 Main window with row menu, add translation and hint
- [x] 4.2 Wizard
- [x] 4.3 Settings
- [x] 4.4 Texts in English and Russian; test that both tables have every text
- [x] 4.5 README: the app first, then `lt`
- [x] 4.6 One line per row, option, key, profile and field; test the heights and the smallest window
- [x] 4.7 Icons with tooltips for the usual states; test the icons and the tooltips
- [x] 4.8 Language by code on the row, a list of languages with a search; test the search, the keys and a long list
- [ ] 4.9 Compact main page of 336 px with the route on every row and options below it; the window follows its height; replaces the layout of 4.6 and 4.7
- [ ] 4.10 Switch the original off from the options

## 5. Manual checks (user)

- [ ] 5.1 Empty config to a translated video, then a Zoom or Telegram call, without a terminal
- [ ] 5.2 Add a TV during a call; change its language; remove it
- [ ] 5.3 Second profile with other headphones; switch; delete
- [ ] 5.4 No network during a call: the window names the messenger that gets the untranslated voice
