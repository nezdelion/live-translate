<div align="center">

<img src="crates/lt-ui-slint/icons/live-translate.svg" width="96" alt="">

# Live Translate

**Hear any video or call in your language, and be heard in theirs.**

![Rust](https://img.shields.io/badge/Rust-2024-b7410e)
![Linux](https://img.shields.io/badge/Linux-PipeWire-2f6fde)
![macOS](https://img.shields.io/badge/macOS-12%2B_preview-8a94a6)
![Windows](https://img.shields.io/badge/Windows-10%2B_preview-8a94a6)

<img src="assets/window.png" width="700" alt="The main window: translations of a call both ways and of a TV; on the right the options of the first one are open">

</div>

Live Translate takes the sound of an app or your microphone, translates the speech with Gemini
Live Translate and speaks it into your headphones or into a virtual microphone for the call.

<p align="center">
<img src="assets/sound.svg" width="760" alt="The sound of the player or messenger goes through LT · App sound and Live Translate to your headphones; your microphone goes through Live Translate and LT · Translated mic to the messenger">
</p>

- **Several translations at once.** Both sides of a call and a video on the TV, each with its own
  language and switch.
- **The original stays.** On Linux it plays quietly under the translation and comes back at full
  volume when the translation stops or fails.
- **Pauses are not sent.** Audio goes to the service only while there is sound, and the session
  closes after a long pause.
- **Keeps up with fast video.** Speech plays at 0.5x to 3x without a change of pitch.
- **Keys stay safe.** They are kept in the secret store of the system, never in a config file.

## Install

Download the archive for your system from the
[latest release](https://github.com/nezdelion/live-translate/releases/latest). It holds two
programs with the same settings: `live-translate`, the app with a window and a tray icon, and
`lt`, the command line.

On Linux you need PipeWire with `pipewire-pulse`, `pactl` and glibc 2.36 or later (Debian 12,
Ubuntu 24.04, Fedora 37). Put both programs into a folder of your `PATH`, for example
`~/.local/bin`, then add the app to the application menu:

```sh
live-translate --install-desktop
```

## Usage

Open Live Translate from the menu. The first start asks for three things:

1. **Key.** Google Gemini translates the speech. **Get key** opens the page where you create one.
2. **Languages.** Yours and, if others should hear you translated, theirs.
3. **Output.** Your headphones. With speakers the microphone picks up the translation in calls.

Then choose `LT · App sound` as the speaker in your player or messenger and, for your own
speech, `LT · Translated mic` as the microphone. Press **Start**.

Every translation has a row: the dot shows whether it works, the switch turns it off, and a press
on the name opens its options. **Add translation** adds another app without stopping a call.
Closing the window leaves the translation running in the tray.

A key of the free tier costs nothing, but Google may use what you send to improve its products:
do not use it for private calls.

The same in a terminal:

```sh
lt setup
lt run
```

[The command line](docs/cli.md) describes devices, keys, profiles and all options.

## macOS

Preview, macOS 12 or later. Virtual devices and the guided setup are not there yet: the sound of
other programs needs a loopback driver such as BlackHole, and the first profile is made by
commands. See [Live Translate on macOS](docs/macos.md).

## Windows

Preview, Windows 10 (1809) or later. It translates what plays on an output or your microphone;
the first profile is made by commands, and being heard in a call needs a virtual cable. See
[Live Translate on Windows](docs/windows.md).

## Development

`cargo build --workspace` and `cargo test --workspace`; the packages, the end-to-end tests and
the structure of the code are in [Development](docs/development.md).

[MIT](LICENSE)

<a href="https://slint.dev"><img src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png" width="120" alt="Made with Slint"></a>
