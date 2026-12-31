# Tasks

Needs `add-windows-base` and the system-independent groups of `add-macos-app-sound` (2 and 4).

## 1. Probe on Windows 11

A small program outside the workspace. Results go to design.md before group 2.

- [ ] 1.1 Capture of a browser with its mixer volume at 100%, 15%, 0.01% and muted: whether the captured level changes; the same on Windows 10 if there is one
- [ ] 1.2 Capture on real, Bluetooth and HDMI outputs, and when the application changes its output
- [ ] 1.3 Processes and sessions of Chrome, Edge, Firefox, Zoom, Telegram, Teams and a player
- [ ] 1.4 The self-check of the order against the browser, with changes of the volume during the sound
- [ ] 1.5 End of the app by the Task Manager: whether the watcher survives
- [ ] 1.6 Volume left turned down after a kill and after a restart of the application

## 2. Adapter

- [ ] 2.1 `original` in `Features`, used by the engine; the shared state of the three backends
- [ ] 2.2 `windows/apps.rs`: list, process trees, names; unit tests with the data of 1.3
- [ ] 2.3 `windows/capture.rs`: capture, several trees, application that quits and returns, correction of the level; unit tests of the mix and the correction
- [ ] 2.4 `windows/volume.rs`: turn down, new sessions, put back, the file; unit tests for two sessions, a restarted application, an application that starts later, the changed volume of the user and a damaged file
- [ ] 2.5 The watcher in both programs; test that it puts the volume back after a kill
- [ ] 2.6 Texts for Windows in the wizard and the window: no permission step

## 3. Finish

- [ ] 3.1 By hand on Windows 11: empty config to a translated video; a call in Zoom, listening only; the app killed in the Task Manager; the application restarted
- [ ] 3.2 README: Windows, known limits; version
- [ ] 3.3 fmt, clippy `-D warnings`, unit and end-to-end tests on Linux, `openspec validate add-windows-app-sound --strict`
