## MODIFIED Requirements

### Requirement: Repeated commands
For each mutating command the suite SHALL run it twice with the same parameters and check, per a table giving the start state and both expected results, exit code, output, bytes of config, bindings and persistence, and the relevant graph objects. The second call of a creating command SHALL fail naming the entry, change nothing and not read a key value.

#### Scenario: Same stored key twice
- **WHEN** `lt keys add work --tier free` runs a second time with stdin left open and empty
- **THEN** it exits 1 naming `work` at once, without waiting for input

#### Scenario: Same sink twice
- **WHEN** `lt devices add-speaker e2e_in` runs twice
- **THEN** the second call exits 1 naming `e2e_in` and the graph has exactly one `e2e_in`

#### Scenario: Same device removed twice
- **WHEN** `lt devices remove e2e_in` runs twice
- **THEN** the second call exits 1 naming `e2e_in` and nothing changes, and with `--if-exists` it exits 0 and nothing changes

#### Scenario: Unchanged draft saved again
- **WHEN** `lt config edit` is saved without changes
- **THEN** it reports no changes, exits 0 and the config bytes are unchanged

#### Scenario: Run again after stop
- **GIVEN** `lt run video` was interrupted
- **WHEN** it runs again with the same input
- **THEN** it translates as before and the fake sees a new session

### Requirement: Concurrent processes
The suite SHALL check against an active run in another process: a second `lt run` exits 3 naming profile and pid; removing a device or key used only by that run, or renaming its profile, exits 3 naming the run and works after it stops; a SIGKILLed run does not block the next; a second `devices add-speaker` started while the first is held inside its transaction waits and then also persists.

#### Scenario: Second run
- **GIVEN** `lt run video` is translating
- **WHEN** `lt run call` starts in another process
- **THEN** it exits 3 naming `video` and its process id, and `video`'s output has no gap longer than 200 ms

