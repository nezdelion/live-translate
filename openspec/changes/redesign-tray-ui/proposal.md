# Proposal

## Why

The first tray UI (`add-slint-tray-ui`, never merged) mirrored engine entities page by page, and the user could not get it to work. `lt setup` then showed what works: a few questions and no entity names. The window follows it. User's tasks:

1. Hear a video, stream or call partner translated into my language.
2. Let a call partner hear my speech translated.
3. Several at once: my call, the kids' video on the TV, each with its own language and key.
4. Set it up once, then never see endpoints or devices again.

Product rules: untranslated audio is better than silence, for the microphone too; the user sees when their voice goes out untranslated; no switch between a free and a paid key without the user.

## What Changes

- **Main window**: one row per translation of the active profile: one line with caption, state, last phrase, language and on/off; the cause of a failure below it. The options of a row hold route, device, key, original volume and removal. "Add translation" asks three questions and creates the virtual device itself.
- **Wizard**: the questions of `lt setup` in a window, on the same engine operation, at first start and for "Set up another profile".
- **Settings**: profiles (set up another, delete), keys, launch at login, start translation at launch.
- **Tray**: Open, Start/Stop, Quit; an icon with three states.
- **Fix in `lt setup`**: a repeated setup no longer moves `speak` to the key of `listen`.

Later, not in this change: one button for all microphone translations, microphone language in the tray, renaming and duplicating profiles, editors of providers, prices, voices and speed, custom captions, cost per row.

## Capabilities

### New Capabilities
- `main-window`, `setup-wizard`, `settings-window`, `tray-app`.

### Modified Capabilities
- `engine-api`: the setup operation takes the profile name and the choice of untranslated voice, and keeps the key of `speak`.

`add-slint-tray-ui` is withdrawn and its directory removed.

## Impact

- New crate `lt-ui-slint` on branch `feat/tray-ui`: instance, desktop, notifier, shutdown, UI state and tray backend are taken from `feat/slint-tray-ui` and adapted; the presenter and views are new.
- `lt-core`, `lt-engine`: setup operation; setup rules shared with `lt-cli` move here. No config format change.
- Version 0.5.0.
