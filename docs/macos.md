# Live Translate on macOS

macOS 12 or later. Live Translate cannot create virtual devices there: to translate the sound of
other programs, install a loopback driver, which is an output and an input at once. For example
[BlackHole](https://github.com/ExistentialAudio/BlackHole):

```sh
brew install blackhole-2ch
```

Restart the Mac after installing it.

Download the app from the [releases](https://github.com/nezdelion/live-translate/releases/latest):
`macos-arm64` for Apple Silicon, `macos-x86_64` for Intel. Drag **Live Translate** to
Applications in Finder, which also replaces an older one, and put `lt` into a folder of your
`PATH`.

The programs are not signed by Apple, so macOS refuses the first start. Allow it in System
Settings, Privacy & Security, **Open Anyway**, or remove the mark of a downloaded file:

```sh
xattr -dr com.apple.quarantine "/Applications/Live Translate.app" lt
```

The app has an icon in the menu bar and none in the Dock. Closing the window leaves it running; quit
from the menu of the icon.

There is no guided setup on macOS, so make the first profile with commands. `lt devices list`
shows the names: `out:...` is an output, `in:...` a microphone, and a loopback driver is listed
once, as an output. Put yours in place of `HEADPHONES` and the like, and keep the quotes.

```sh
lt keys add work --tier paid
lt devices list
lt config language en
lt profiles add main
lt profiles add-direction main video --input out:BlackHole2ch_UID --output "out:HEADPHONES" --key work
lt run main
```

Then choose BlackHole as the output in the player or messenger, or in the sound settings of the
system. Without `--output` the translation plays into the output of the system, except while that
is a source of the translation.

**Hearing the original.** What plays into BlackHole is silent for you. To hear it too, open Audio
MIDI Setup, create a Multi-Output Device with your headphones and BlackHole, and choose it in the
player. Name the headphones themselves in `--output`: the translation is not played into a
combined device that contains its own source.

**Your own speech in calls.** This needs a second loopback driver, such as `blackhole-16ch`:

```sh
lt profiles add-direction main me --input "in:MICROPHONE" --output out:BlackHole16ch_UID --language de --key work
```

Choose the second driver as the microphone in the messenger.

**Microphone permission.** macOS asks for it at the first start of a translation, and it is
needed for BlackHole too. If you refused, allow it in System Preferences, Security & Privacy,
Privacy, Microphone (from macOS 13: System Settings, Privacy & Security, Microphone). For `lt` the
permission belongs to the terminal it runs in.

Settings are in `~/Library/Application Support/live-translate` and key values in the Keychain.

Known limitations:

- No virtual devices of its own, and no control over the volume of the original.
- After a new build macOS may ask for the microphone and the Keychain again, because the app is
  signed only for this Mac.
- **Launch at login** remembers where the app is: turn it off and on after moving the app.
- Cmd+Q ends the app at once, without the total of the run in the log.
- Apple Silicon is checked by the compiler only.
