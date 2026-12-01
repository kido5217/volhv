# Spec Delta

## ADDED Requirements

### Requirement: Log section resolves with safe defaults
The settings schema SHALL define a `[log]` section with keys `directive` (level-filter string), `path` (directory for file logging), and `keep` (number of dated log files retained), resolved through the existing layers with compiled-in defaults: `directive` = `info`, `path` unset (file logging disabled), `keep` = 14. The `keep` value is meaningful only when `path` is set.

#### Scenario: Absent section disables file logging
- **WHEN** no `[log]` section appears anywhere in the resolved sources
- **THEN** resolution succeeds, the directive is `info`, and no log file is created by any command

#### Scenario: Section values reach the application
- **WHEN** the config file sets `directive`, `path`, and `keep` under `[log]`
- **THEN** resolution succeeds and yields exactly those values to the application (this change introduces no display surface for them)

### Requirement: Log section validation fails fast with key-named errors
An invalid `log.directive` (not parseable as a level-filter directive string, comma-separated multi-directive form included), an invalid `log.keep` (less than 1), or a `log.path` that cannot be created as or used as a directory SHALL abort startup, naming the offending setting key and stating the rule violated, without printing file contents, configured values, or secret values. Directory creation happens during this validation, so path errors join the same violation batch as the other rules.

#### Scenario: Unparseable directive names the key
- **WHEN** the config file sets `log.directive = "volhv=verbose"`
- **THEN** startup fails with an error naming `log.directive`

#### Scenario: Zero keep rejected
- **WHEN** the config file sets `log.keep = 0`
- **THEN** startup fails with an error naming `log.keep`

#### Scenario: Unusable path names the key
- **WHEN** the config file sets `log.path` to a location that exists as a regular file or cannot be created (e.g. under `/proc`)
- **THEN** startup fails with an error naming `log.path`

#### Scenario: Unknown key inside the section names the dotted key
- **WHEN** the config file contains a `[log]` key the schema does not define (e.g. `kepp`)
- **THEN** startup fails with an error naming `log.kepp`
