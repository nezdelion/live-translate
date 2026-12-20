# Proposal

## Why

`lt run` without a name fails with "no default profile" right after the user created their only profile, because no profile has started yet. With one profile there is nothing to choose.

## What Changes

- Starting the last profile when none is remembered (or it no longer exists) starts the only profile when exactly one exists. With two or more, it still fails with "no default profile" and the list.
- Fix, version 0.3.1.

## Capabilities

### Modified Capabilities
- `profiles`: last profile falls back to the only profile.
