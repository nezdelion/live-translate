## ADDED Requirements

### Requirement: Clients in device list
`lt devices list` SHALL show for each managed device its clients, or `-` when there are none, and mark the default output endpoint.

#### Scenario: Speaker used by a browser
- **GIVEN** Firefox plays into `lt_listen`
- **WHEN** the user runs `lt devices list`
- **THEN** the line of `lt_listen` shows `clients: Firefox`
