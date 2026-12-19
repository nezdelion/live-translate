## ADDED Requirements

### Requirement: Passthrough of directions switched one by one
Only running directions SHALL control passthrough devices: a direction that is `off`, removed or stopped by an error SHALL control nothing, a direction started during a run SHALL count as translating from its own start, like a run start, and a direction restarted by a change SHALL count as translating through the restart.

#### Scenario: Call row switched off
- **GIVEN** microphone `lt_speak` with passthrough and original volume 0, output of running direction `call_out`
- **WHEN** the user disables `call_out` while `tv` keeps running
- **THEN** `lt_speak` returns to 100% and the other side hears the microphone untranslated

#### Scenario: Row restarted
- **GIVEN** speaker `lt_listen` with original volume 0.15, input of running direction `call_in`
- **WHEN** the user changes the target language of `call_in`
- **THEN** `lt_listen` stays at 15% while `call_in` restarts and is translating again

## MODIFIED Requirements

### Requirement: Passthrough feedback check
Audio the enabled directions of a profile play, followed through speaker passthroughs, SHALL NOT reach the input of any of its enabled directions; disabled directions SHALL be ignored. The check SHALL run on profile save with explicit outputs, at run start and on every default output change with the resolved default (a direction that would close the path stops playing with an error, like a direct loop), when a direction is enabled or added to a running profile, and before a live target change, which SHALL be refused when it would close such a path.

#### Scenario: Loop through headphones
- **GIVEN** speaker `lt_listen` passes through to headphones `H`
- **WHEN** a profile has a direction with `input = "H"` and a direction playing translation into `lt_listen`
- **THEN** the profile is refused naming the path `lt_listen` to `H`

#### Scenario: Default output closes the loop
- **GIVEN** a running direction with input `H` and omitted output, and speaker `S` with passthrough to `H`
- **WHEN** the default output changes from `K` to `S`
- **THEN** the direction stops playing and reports the loop, and resumes playing when the default changes back to `K`

#### Scenario: Live change creates a loop
- **GIVEN** a running profile translating from `H` into `lt_listen`, whose passthrough goes to `K`
- **WHEN** the passthrough of `lt_listen` is changed to `H`
- **THEN** the change is refused naming the path, and the old loopback stays

#### Scenario: Loop through a disabled direction
- **GIVEN** speaker `lt_listen` passes through to headphones `H`
- **WHEN** profile `home` has a disabled direction with `input = "H"` and an enabled direction playing into `lt_listen`
- **THEN** the profile is stored, and enabling the first direction is refused naming the path `lt_listen` to `H`
