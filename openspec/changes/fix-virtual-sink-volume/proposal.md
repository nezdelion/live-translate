# Proposal

## Why

Turning down or muting `LT · App sound` in the volume control of the desktop left the translator without sound: at 10% volume 0.1% of the level reached it. By default PipeWire applies the volume of a null sink to its monitor, which is what the app captures. The same holds for the playback sink of a virtual microphone and what the other side hears.

## What Changes

- Virtual sinks are created with `monitor.channel-volumes=false`: their volume and mute change nothing.
- An existing device gets it when it is created again: a persistent one after `lt devices reconcile` and a restart of the audio server or a new login.
- The original in the headphones no longer follows the volume of the virtual speaker; it has its own volume in the app.
- Fix, version 0.5.1.

## Capabilities

### Modified Capabilities
- `virtual-devices`: the volume of a virtual sink does not affect what is captured.
