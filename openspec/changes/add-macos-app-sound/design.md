# Design

## Context

Core Audio process taps (`AudioHardwareCreateProcessTap`, macOS 14.2) give the mix of a list of processes. A tap is read through a private aggregate device with an IOProc. With `mutedWhenTapped` the processes are silent only while the tap is read. Bindings are in `objc2-core-audio`.

In the engine a speaker with `passthrough` already has what an application needs: an input name, the place where the quiet original plays, `original_volume`, the fallback to 100% when translation is lost. `PassthroughControl` hides how this is done.

## Goals / Non-Goals

Goals: listening on macOS without a driver; the original never lost through our fault; the translation part of the engine unchanged.

Non-goals: capturing a single tab or window; an exact moment of switching between the original and the quiet mix (a short gap or overlap is accepted, as on Linux).

## Decisions

### An application is a managed device

`[[devices]]` with `kind = "app"`, `app = "com.google.Chrome"` (bundle ID), `description = "Google Chrome"`, optional `passthrough` and `original_volume`. Directions refer to its id. Alternative: `input = "app:com.google.Chrome"` without a device. It needs no new kind, but there is no place for the volume and the target of the original, and rows, removal and hints work with devices.

The id is `app_` and the bundle ID, shortened with a hash when over 48 characters. The same application is thus one device for all profiles. Two devices with the same application are refused: they would silence the application for each other.

### What `passthrough` means here

At 100% there is no tap for the original: the application plays by itself, on its own output. Below 100% the application is silenced and the app plays its sound into `passthrough` with that volume. Without `passthrough` the original is never touched and plays at full volume under the translation. So `set_volume(id, v)` creates the tap when `v < 1` and removes it when `v = 1`; the applier of the engine stays as it is.

### Two independent taps

Capture reads one tap that does not silence. The quiet original is another tap with `mutedWhenTapped`, in an aggregate device together with the target output, with one IOProc from input to output, so the system keeps the clocks together and no buffer of ours is needed. Alternative: one tap shared by both. It ties `AudioBackend` and `PassthroughControl` together, and an error in one would break the other.

Taps and aggregate devices are private, so they disappear with the process, and the application is heard again after a crash without a restore.

### Processes of an application

Browsers play from helper processes. A process belongs to the application when its bundle ID is the bundle ID of the application or starts with it and a dot, or when its executable is inside the bundle of the application. The list of audio processes is observed and the taps are updated when it changes. `bundleIDs` of the tap description would do this in the system but exists only since macOS 26, so it is not used.

Safari plays from a WebKit process that belongs to the system and is shared by all applications with web pages. If the probe finds no public way to tell whose it is, Safari is not offered.

### State without a server

Nothing lives outside our process, so the state of an application device comes from the config: it is always present where applications are supported, and its original is at 100% when no run is active. `ensure` calls `create`, which on macOS only records the bundle ID behind the name for this process. While another process runs, the volume is unknown.

`clients` of the device is the application itself while it plays sound; the existing rule "no application connected" then works with another hint. An application that is not running gives `Unavailable`, and capture continues when it starts.

### Permission

There is no public call for the state of this permission, and without it the tap gives zeros. The check: our process plays a short signal, taps itself with `muted`, so nothing is heard, and looks for a signal that is not zero. It runs before the first capture of a process; the first time the system asks the user. The result is a new `CaptureEvent::NotAllowed`, so that the window can offer the right page of System Settings. Alternative: the private `TCC` framework, which may change without notice.

The bundle needs `NSAudioCaptureUsageDescription`. For `lt` in a terminal the permission belongs to the terminal application, and some terminals never ask; the message says so.

### Older macOS

The tap functions are looked up at run time. Below 14.2 `features().apps` is false, applications are not offered and an application device from the config fails with "needs macOS 14.2".

## Risks

- Unverified assumptions, checked by the probe before anything else: a tap that does not silence still gets sound while another one silences the application; the own process can tap itself; the matching of processes for Chrome, Firefox, Zoom and Telegram; one aggregate device with a Bluetooth output. If two taps do not work together, capture and original share one tap inside `macos/tap.rs`; the ports do not change. If the check of the permission does not work, only zeros while the application plays are left as a sign, and the text says "may be not allowed".
- The user may take the first request of the system for something suspicious: the wizard explains it before it appears.
- Muting affects the application on all its outputs: a call in the browser is also quiet while a video in the same browser is translated. Known limit, stated in README.
