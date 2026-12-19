## MODIFIED Requirements

### Requirement: Fatal provider errors
The suite SHALL check that a rejected key, denied permission or configuration error on one direction stops only that direction while the other plays a long answer with over 1 s left: the failed direction's error names its kind, direction and key, no further connection for it, the other direction's output continues without a gap longer than 200 ms, and after Ctrl+C `lt` prints the summary and exits 1.

#### Scenario: Invalid key in duplex
- **GIVEN** profile `call`, `call_out` playing a marked 5 s burst with over 1 s left, and the fake rejecting `call_in`'s key
- **WHEN** sound plays into `call_in`'s input
- **THEN** `call_in` stops with an error naming `call_in` and its key, the fake sees no further connection for `call_in`, `call_out`'s burst plays to the end, and after Ctrl+C `lt` exits 1
