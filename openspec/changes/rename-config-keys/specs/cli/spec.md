## MODIFIED Requirements

### Requirement: Device commands
The CLI SHALL provide `lt devices list`, `lt devices add-speaker <id> [--description D] [--persist]`, `lt devices add-mic <id> [--description D] [--persist]`, `lt devices persist <id> on|off` and `lt devices remove <id>`. There SHALL be no `add-sink` command.

#### Scenario: Add sink
- **WHEN** the user runs `lt devices add-speaker video_in --description Video-In --persist`
- **THEN** the virtual sink `video_in` is created, stored with kind `speaker`, marked persistent, and the command exits 0

#### Scenario: Earlier command name
- **WHEN** the user runs `lt devices add-sink video_in`
- **THEN** the CLI exits 2 as invalid usage and creates nothing
