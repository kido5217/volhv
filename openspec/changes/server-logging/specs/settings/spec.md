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
An invalid `log.directive` (unparsable as a directive string, empty or whitespace-only, multi-directive form accepted), an invalid `log.keep` (less than 1, regardless of `path`), or a `log.path` that cannot be created or used as a directory SHALL abort startup, naming the key and stating the rule violated, without printing file contents, configured values, or secret values. Path directory creation and a write probe happen during validation, joining the same violation batch.

#### Scenario: Unparseable directive names the key
- **WHEN** the config file sets `log.directive = "volhv=verbose"`
- **THEN** startup fails with an error naming `log.directive`

#### Scenario: Zero keep rejected
- **WHEN** the config file sets `log.keep = 0`
- **THEN** startup fails with an error naming `log.keep`

#### Scenario: Unusable path names the key
- **WHEN** the config file sets `log.path` to a location that exists as a regular file or cannot be created (e.g. under `/proc`)
- **THEN** startup fails with an error naming `log.path`

## MODIFIED Requirements

### Requirement: Fail-fast validation
At resolution time the server SHALL reject a `url` that is not an absolute http/https URL (empty fails), carries userinfo, or contains raw or escaped whitespace or control characters before parsing — per the scenarios below. It SHALL reject config keys the schema does not define, naming each — nested keys by dotted path (e.g. `log.kepp`). Validation SHALL fail startup listing every violated rule at once, without printing secret values.

#### Scenario: Malformed URL fails startup
- **WHEN** the config file gives `url = "not a url"`
- **THEN** startup fails with an error identifying the `url` setting

#### Scenario: URL with credentials fails startup
- **WHEN** the config file gives `url = "https://user:pw@x.test"`
- **THEN** startup fails with an error identifying the `url` setting, and the error does not contain the credential

#### Scenario: URL with hidden whitespace or control characters fails startup
- **WHEN** the config file gives a `url` containing a whitespace or control character, raw or escaped (e.g. `url = "https://a.test\n@evil.test/x"`)
- **THEN** startup fails with an error identifying the `url` setting, and the value never resolves to a host the operator did not write

#### Scenario: Unknown key names the key
- **WHEN** the config file contains a settings key the schema does not define (e.g. `modle_id`)
- **THEN** startup fails with an error naming the unrecognized key

#### Scenario: Unknown key inside a nested section names the dotted path
- **WHEN** the config file contains a key the schema does not define under `[log]` (e.g. `kepp`)
- **THEN** startup fails with an error naming `log.kepp`
