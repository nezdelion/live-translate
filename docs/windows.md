# Live Translate on Windows

Windows 10 (1809 or later) and 11, x86_64. The window, the tray icon, launch at login and
nearly all commands of `lt` are the same; virtual devices, the volume of the original and the
guided setup are not there yet. The input of a translation is a microphone or an output of
Windows: whatever plays on that output is translated.

Download `windows-x86_64` from the
[releases](https://github.com/nezdelion/live-translate/releases/latest) and unpack it into a
folder of its own. Windows may warn at the first start, because the programs are not signed:
choose **More info**, **Run anyway**.

The first profile is made by commands. This one translates what plays on the speakers into the
headphones; `lt devices list` shows the names to use, which have braces and need quotes:

```sh
lt keys add work --tier paid
lt devices list
lt profiles add main
lt profiles add-direction main listen --input "{0.0.0.00000000}.{speakers}" --language en --key work --output "{0.0.0.00000000}.{headphones}"
lt run main
```

After that the profile also starts from the window of `live-translate`.

To translate only one app, or to be heard translated in a call, install a virtual cable, for
example [VB-CABLE](https://vb-audio.com/Cable/). Windows lists its two ends as two devices;
what plays into `CABLE Input` is recorded from `CABLE Output`:

- **One app.** Choose `CABLE Input` as the output of the app (Settings > System > Sound >
  Volume mixer) and use it as `--input`.
- **Your own speech.** Add a direction with your microphone as `--input` and `CABLE Input` as
  `--output`, and choose `CABLE Output` as the microphone in the messenger. One cable carries
  one of the two; both at once need two cables.

Known limits:

- The input and the output of a direction must be different devices. A loop through a cable,
  whose ends are two devices, is not recognized.
- With a cable you do not hear the original.
- If the microphone gives an error, allow it to desktop apps in Settings > Privacy & security >
  Microphone.
- Windows decides whether a second launch may bring the window to the front; otherwise its
  button in the taskbar flashes.

The config is in `%APPDATA%\live-translate`, the key bindings and the app log in
`%LOCALAPPDATA%\live-translate`, the key values in the Credential Manager. `lt config edit`
opens Notepad unless `EDITOR` is set.
