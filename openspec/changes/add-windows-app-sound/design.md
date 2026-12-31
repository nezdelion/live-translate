# Design

## Context

`ActivateAudioInterfaceAsync` with process loopback captures the sound of a process and its children, on whatever output it plays, without a permission. Microsoft documents it from build 20348, so for users it is Windows 11; updated Windows 10 is reported to work too. Nothing in it silences the original. The volume of an application in the mixer is `ISimpleAudioVolume` of its audio sessions.

Whether the capture is taken before or after that volume is not documented, and published reports disagree: two projects measured that it is taken before (hyperwhisper-app PR 1895, peresmeshnik PR 12), another says after, not measured by itself (AudioMosh PR 92).

## Goals / Non-Goals

Goals: the behavior of `app-sound` with public functions of Windows only.

Non-goals: moving applications to another output. The interface for it (`AudioPolicyConfig`) is not public.

## Decisions

### The original is turned down, not mixed

`set_volume(id, v)` multiplies the volume of every audio session of the application by `v`; `v = 1` puts back the saved one. The original stays where the application plays, with no delay and no gap, and there is no second stream. `passthrough` therefore only says that the original is controlled; its target is not used, and the interfaces set it as on macOS. `Features` gets `original: Routed | Volume` for this: with `Volume` the target of an application device is neither checked for presence, nor counted in the feedback check, nor moved with the output.

### One state for the adapter

Capture gets only a name, and the volume control only a device id, while both need the application and the current factor. So on Windows `lt-platform` builds the audio, device and passthrough backends together around one shared state: the known application devices, their sessions, the factor and the saved volumes.

### Several sessions

The saved volume belongs to a session, not to an application: sessions at 80% and 40% become 12% and 6% at a factor of 0.15. `get_volumes()` reports the factor, not the volume in the mixer: the requested one when every session has its saved volume times the factor, else the one of the session that differs, so the reconcile sets them all again. A new session that starts with the turned-down value, which Windows remembered, takes the saved volume of its application instead of being turned down twice.

Alternative: silence the application and play the captured sound into `passthrough`, as on macOS. It lets the original follow the headphones of the translation but adds a delay and a stream that can fail.

### Order of volume and capture

The adapter works in both cases. It finds out which one is true by capturing its own process: a quiet tone with its own session turned down. If the capture is taken after the volume, the captured samples are divided by the current factor. The probe checks this against a browser, with changes between 100%, 15% and 0 during the sound; the corrected level must stay within 1 dB. If that does not hold, or the self-check gives no answer, the original is left at full volume and the row says why. For this the capture is in float, and the lowest factor is 0.0001 instead of 0, which cannot be heard. Mute is never used, since it can silence the capture.

### Volume after a crash

Windows remembers the volume of an application, so after a crash it would stay quiet, also after a restart of the application. Two protections:

- before the first change the original volumes are written to a file; the existing restore at the start of the app and of `lt run` puts them back. An application that does not run yet has no session, so its entry stays in the file until its session appears;
- a watcher, the same executable with an internal argument, waits for the end of the main process and does the same. It has no window and ends after that. Both `lt.exe` and `live-translate.exe` recognize the argument before anything else, so it needs no second instance and no engine. Nothing is turned down before the file is written and the watcher runs; if either fails, the translation goes on with the original at full volume and a warning.

Only volumes that still have the value set by the app are put back, so a later choice of the user in the mixer stays. A change of the user in the mixer during translation is undone within 5 s by the reconcile of the engine: a known limit, the volume is set in the app.

### Which processes

`app` is the file name of the executable, for example `chrome.exe`: paths change with updates. The name shown comes from the description in the file. The capture is on the topmost process with this name, which includes helpers; several such trees are captured each and mixed. Sessions belong to the application by the process id in the same tree; new ones are seen through a session notification and turned down at once. The process of the app itself is never offered.

The device id is `app_` and the name, with characters not allowed in an id replaced and a hash added when something was replaced or cut.

### Availability

`features().apps` is found by trying to open a capture of the own process, not by the build number.

## Risks

- Protected video may give silence: the row says that the application plays nothing.
- An application that changes its own volume while it is turned down: the reconcile sets it again.
- Start of the watcher may look suspicious to an antivirus while the executable is not signed.
- All sessions of an application are turned down together: a call and a video in one browser, as on macOS.
