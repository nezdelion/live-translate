# Design

## Context

A run is built in `run.rs::start` as one unit: keys resolved for all directions, outputs and captures opened in A/B order, one loop check, one `cancel` watch shared by all runners. `actor.rs::changed` compares the whole profile and the keys/providers of all directions (`affects`) and, on any difference, halts the run and queues a full restart. Labels are `char` (`direction_label(index)`) in `api.rs` events and status, validation paths and CLI output. Fatal session errors halt the whole run.

## Goals / Non-Goals

Goals: stable direction ids, `enabled`, any number of directions, per-direction start/stop/restart inside one run, partial start, fatal errors scoped to a direction.

Non-goals: profile switch that keeps shared directions; several active profiles; per-direction leases; connected applications (`add-device-clients`).

## Decisions

### Direction identity
`Direction` gains `id: String` (required; same rule as names: 1-64 characters, no control characters; unique in the profile) and `enabled: bool` (default true, omitted from the file when true). Events, status, warnings and validation paths use the id where they used `A`/`B`. Ad-hoc runs use the id `adhoc`. No default id: a positional default would shift when a direction is removed and restart the others.

Alternative considered: dropping profiles and keeping directions at the top level; rejected by the user for now.

### One run, directions by id
`Run.directions` becomes a map by id, kept in profile order for display. Each `RunningDirection` gets its own cancel watch, its own output and capture, its own task. The run keeps the lease, the config snapshot, the passthrough applier targets and the event sequence. The run-wide `cancel` is replaced by cancelling every direction.

Starting one direction is the body of today's per-direction loop in `start` (resolve key, warnings, open output, open capture, loop check, build `Runner`), extracted so both run start and live changes call it. Stopping one direction is today's halt applied to one direction: cancel, deactivate and flush its output immediately, teardown in the background within the shared 2 s budget.

### Key value and approval changes
Replacing a key's value or approving it for an endpoint does not change `Config`, so the store notifies the actor with the key name; the directions using that key restart (a direction in `error` because of that key starts again).

### Run lease
Whenever the set of running directions changes (start, stop, restart with other endpoints or key), the run updates its lease info under the state lock, so another process's checks see the keys, endpoints and passthrough devices actually in use.

### Direction generation
Each start of a direction gets a new generation number. Notes from runner tasks (fatal, state, usage) carry `(id, generation)`; the actor drops notes of an older generation, so a late fatal from a session being torn down cannot stop the restarted direction.

### Usage across restarts
Usage is kept per direction id in segments; a segment closes when a restart changes the direction's key or provider and keeps that key's tier and provider for pricing: the open segment uses the current prices of its provider, as today; a segment freezes its prices when it closes, so removing the provider or key later does not lose its cost. Removed directions keep their segments in the run totals and the final usage. The final usage also carries, per direction, whether it ended with a fatal error during the run; `lt run` takes its exit code from that, not from events it may have missed.

### Applying a change to the running profile
`affects` becomes per direction. For the running profile, old and new directions are matched by id:

- same id, same settings, same key entry and provider connection: untouched (prices still recompute);
- same id, anything else differs: stop and start that direction;
- id gone, or `enabled` turned false: stop it, state `off` (gone directions leave the profile list of the status; their usage stays there among removed directions);
- new id, or `enabled` turned true: start it.

Changes to keys and providers restart exactly the directions whose key or provider connection changed. Rename, passthrough target and volume handling stay as they are. A change queued while the run is starting is applied after start, as today.

A restart that fails leaves the new settings saved and the direction in `error` with the cause; other directions are not touched (today the whole run stops).

### Partial start and run end
At run start each enabled direction starts independently; a direction that cannot start (missing key, missing non-managed endpoint, loop through the default output) goes to `error`, the others run. Start fails as a whole only when no enabled direction starts, or the profile has no enabled direction ("nothing to run"). The run ends by itself with a fatal outcome when at least one direction is enabled and every enabled direction is in `error` (a fatal session error or a failed start or restart), whatever order this happened in, including disabling the last healthy one. With no enabled direction (all rows `off`) the run stays active until stopped. After a run ended this way the user starts it again.

### Fatal errors
A fatal session error stops its direction (no retry, pending translated audio of that direction discarded, state `error` naming the direction and key). Other directions keep running, including ones with the same key; they fail on their own if the key is bad. A direction in `error` restarts when it is changed or switched off and on.

### Devices and loops for a starting direction
`devices::ensure` runs per direction: endpoints of that direction only, disabled directions skipped; a direction that fails it does not start, others do. Starting a direction during a run runs the loop check over the running directions plus the new one, with the resolved default output and passthroughs; a loop fails only the newcomer (a newcomer is always on one side of any new loop, since the running set was loop-free).

### Validation over enabled directions
The one-or-two count rule is removed. Source uniqueness, the own-output loop check and the virtual-microphone loop check consider enabled directions only. Enabling a direction is a save, so it is refused when it would break these rules. Run-time loop checks through the default output already run per direction.

### Passthrough
Devices controlled by passthrough are computed from running directions. A direction that is `off` or stopped controls nothing; a restarted direction counts as translating from its own start, like a run start.

### Commands
`set_direction_enabled(profile, id, enabled)` saves only that field under the state lock (no read-modify-write of the whole profile by the frontend) and is then applied like any other save. Refused for another process's running profile, as every change is today. CLI: `lt profiles enable <profile> <id>`, `lt profiles disable <profile> <id>`.

## Risks / Trade-offs

- [Every direction is its own provider session; three rows on a free key can hit rate limits] -> errors stay per direction; the UI shows them per row.
- [Directions restart one by one on a key change; for a moment some run with the old key] -> acceptable.
- [Two directions on one input cannot both be enabled] -> kept: one capture per source; enabling the second is refused with the reason.
- [Another process edits config in a narrow window: a lease publication queued before a profile change can land after it and drop the new direction's reservation for a moment; a rename of the running profile followed at once by another edit can skip the reservation] -> accepted: needs a second `lt` process editing within milliseconds of a live change (code review 3).
- [Breaking config: every direction needs `id`] -> no release yet; the load error names file, line and the missing field.

## Migration

None in code. The user's `config.toml` gets `id` on each direction once by hand (for example `call_out`, `call_in`, `tv`).
