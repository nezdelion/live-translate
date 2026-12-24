# Proposal

## Why

On Linux the user picks "LT · App sound" as the output of the player. macOS has no virtual devices without a driver, but since 14.2 it gives the sound of a chosen application and can silence the application meanwhile. This needs no driver and no change in the player, and when our app is closed or crashes, the application is heard as usual: untranslated audio is better than silence.

## What Changes

- A device of a new kind, `app`: the sound of one application, chosen by the user. It is the input of a direction like a virtual speaker.
- Under translation the original is quiet, as on Linux; without translation the application plays by itself, untouched.
- `lt setup`, the wizard and "Add translation" on macOS ask which application to translate instead of creating a virtual speaker.
- A missing permission to record system audio, which macOS answers with silence, is recognized and explained.
- Version 0.7.0.

The model is not tied to macOS: Windows has a similar function, and only the adapter would be new.

Not in this change: a virtual microphone (it needs a driver, on every version of macOS), the sound of the whole system, macOS older than 14.2 (there a loopback driver stays, see `add-macos-base`), applications on Linux and Windows, signing and an installer.

## Capabilities

### New Capabilities
- `app-sound`: applications as devices, their original under translation, the permission.

### Modified Capabilities
- `profiles`: device kind `app` and field `app` in the config.
- `engine-api`: the setup operation takes an application.
- `cli`, `setup-wizard`, `main-window`: choosing an application and its hints.

## Impact

- Needs `add-macos-base`. The changes it builds on (`add-audio-passthrough`, `redesign-tray-ui` and the others not archived yet) are archived first.
- `lt-platform`: new `macos/apps.rs` and `macos/tap.rs`. The Linux adapter only refuses the new kind.
- `lt-core`: `DeviceKind::App`, `Device.app`, `DeviceBackend::apps()`. `lt-engine`: rules for the input side of a device apply to both kinds; no change in the translation of sound.
- An older version does not read a config with an application device.
- Checking needs a Mac with macOS 14.2 or later. The first task group is a probe there; nothing else starts before it.
