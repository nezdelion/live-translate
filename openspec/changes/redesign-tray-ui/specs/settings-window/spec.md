# Spec Delta

## Purpose

The few things changed rarely: profiles, keys and start behavior.

## ADDED Requirements

### Requirement: Profiles
Settings SHALL list the profiles, offer "Set up another profile", which opens the wizard, and delete a profile after confirmation. Deleting SHALL stop the profile if it runs here and remove LT speakers that no other profile uses, except `lt_listen`. After the last profile is deleted the wizard SHALL open.

#### Scenario: Delete a profile
- **GIVEN** `work` has a row from "LT · TV" and `main` does not use it
- **WHEN** the user deletes `work`
- **THEN** `work` and "LT · TV" are gone, and `main`, `lt_listen` and `lt_speak` stay

#### Scenario: Delete the last profile
- **WHEN** the user deletes the only profile
- **THEN** the wizard opens and the stored keys are kept

### Requirement: Keys
Settings SHALL list keys with their tier and whether they have a value, never the value, and let the user add a key, replace its value, check it, allow it for a changed endpoint and remove it. Removing a key that rows use SHALL be refused, naming the profiles and rows.

#### Scenario: Replace a value
- **WHEN** the user pastes a new value for key `free`
- **THEN** it is stored and checked, and the result is shown next to the key

#### Scenario: Remove a used key
- **WHEN** the user removes key `free`, which row "TV" of `main` uses
- **THEN** the removal is refused, naming `main` and "TV"

### Requirement: Start behavior
Settings SHALL offer launch at login and start of the last profile when the app starts, both off by default.

#### Scenario: Launch at login
- **WHEN** the user turns launch at login on and then off
- **THEN** the autostart entry in the user's config directory, which starts the app with `--hidden`, appears and disappears

### Requirement: Compact settings
Every profile, key and field of a form, also in the wizard and in "Add translation", SHALL take one line with the label or name before its controls. Only the result of an action, an error or a field opened by the user SHALL add lines.

#### Scenario: Several keys
- **WHEN** settings list the keys `free` and `paid`
- **THEN** each is one line with its name, tier, whether it has a value, and its buttons
