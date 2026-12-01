# settings Specification

## Purpose

Defines how the server resolves its configuration from layered sources, what the resolved settings contain, and the guarantees around validating and displaying them without leaking secrets.

## Requirements

### Requirement: Layered resolution with fixed precedence
The server SHALL resolve settings from exactly two layers for now — compiled defaults and one config file — with the config file overriding defaults. A single resolution step SHALL produce the final settings; no component other than the resolver SHALL read the config file.

#### Scenario: File overrides default
- **WHEN** a default value exists for a setting and the config file provides a value for it
- **THEN** the resolved settings contain the file's value

#### Scenario: Absent file value falls back to default
- **WHEN** the config file omits a setting that has a compiled default
- **THEN** the resolved settings contain the default value

### Requirement: The config file is selected, never named away
The server SHALL read `volhv.toml` from the working directory by default, and SHALL accept a path argument that selects a different file. When the default file is absent, resolution SHALL proceed on defaults alone; when an explicitly selected file is absent, the server SHALL fail with an error naming the path.

#### Scenario: Default file missing is not an error
- **WHEN** the server starts with no path argument and no `volhv.toml` in the working directory
- **THEN** resolution succeeds and every setting holds its compiled default

#### Scenario: Unparseable selected file fails startup
- **WHEN** the selected config file exists but is not valid TOML
- **THEN** startup fails with an error naming the file path and the parse failure

#### Scenario: Explicit path missing fails loudly
- **WHEN** the server starts with an explicit config path that does not exist
- **THEN** startup fails with an error naming the requested path

### Requirement: Settings surface and defaults
Resolved settings SHALL include an LLM section with `url` and `model_id`, each carrying a compiled default (the project's test endpoint and model), and a `key` that defaults to absent and stays optional at resolution — requiring it is the behavior of making an LLM call, not of loading settings.

#### Scenario: Missing key resolves fine
- **WHEN** no `key` is configured anywhere
- **THEN** resolution succeeds and the key is recorded as absent

#### Scenario: Empty key means absent
- **WHEN** the config file gives `key = ""`
- **THEN** resolution succeeds and the key is recorded as absent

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

### Requirement: Secrets never leak through display surfaces
The API key SHALL never appear in process diagnostics: printing resolved settings, error messages, or usage/help output SHALL NOT contain its value in any form, including debug formatting. Displaying settings SHALL replace the key with a fixed redaction marker and SHALL report only whether a key is present.

#### Scenario: Settings display redacts
- **WHEN** a key is configured and the settings-display command runs
- **THEN** the output contains the url and model_id, reports the key as present, and never contains the key's value as a substring

#### Scenario: Error near the secret omits it
- **WHEN** resolution fails on any rule and a key was configured
- **THEN** the error message names the failed settings but never contains the key value

### Requirement: Log section resolves with safe defaults
The settings schema SHALL define a `[log]` section with keys `directive` (level-filter string), `path` (directory for file logging), and `keep` (number of dated log files retained), resolved through the existing layers with compiled-in defaults: `directive` = `info`, `path` unset (file logging disabled), `keep` = 14. The `keep` value is meaningful only when `path` is set.

#### Scenario: Absent section disables file logging
- **WHEN** no `[log]` section appears anywhere in the resolved sources
- **THEN** resolution succeeds, the directive is `info`, and no log file is created by any command

#### Scenario: Section values reach the application
- **WHEN** the config file sets `directive`, `path`, and `keep` under `[log]`
- **THEN** resolution succeeds and yields exactly those values to the application (this change introduces no display surface for them)

### Requirement: Log section validation fails fast with key-named errors
An invalid `log.directive` (unparsable; or blank — empty, whitespace, separators only; multi-directive form accepted), an invalid `log.keep` (< 1, regardless of `path`), or a `log.path` that cannot be created or used as a directory SHALL abort startup, naming the key and the rule violated, never printing file contents, configured values, or secret values. Directory creation and a write probe happen during validation, joining the same violation batch.

#### Scenario: Unparseable directive names the key
- **WHEN** the config file sets `log.directive = "volhv=verbose"`
- **THEN** startup fails with an error naming `log.directive`

#### Scenario: Zero keep rejected
- **WHEN** the config file sets `log.keep = 0`
- **THEN** startup fails with an error naming `log.keep`

#### Scenario: Unusable path names the key
- **WHEN** the config file sets `log.path` to a location that exists as a regular file or cannot be created (e.g. under `/proc`)
- **THEN** startup fails with an error naming `log.path`
