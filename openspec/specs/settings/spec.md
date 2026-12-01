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
At resolution time the server SHALL reject a `url` that is not an absolute URL with `http` or `https` scheme (empty fails); that carries userinfo (a username or password); or that contains whitespace or control characters, raw or escaped, before any parsing. The server SHALL reject config containing settings keys the schema does not define, naming each offending setting. Validation SHALL fail startup listing every violated rule at once, without printing secret values.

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

### Requirement: Secrets never leak through display surfaces
The API key SHALL never appear in process diagnostics: printing resolved settings, error messages, or usage/help output SHALL NOT contain its value in any form, including debug formatting. Displaying settings SHALL replace the key with a fixed redaction marker and SHALL report only whether a key is present.

#### Scenario: Settings display redacts
- **WHEN** a key is configured and the settings-display command runs
- **THEN** the output contains the url and model_id, reports the key as present, and never contains the key's value as a substring

#### Scenario: Error near the secret omits it
- **WHEN** resolution fails on any rule and a key was configured
- **THEN** the error message names the failed settings but never contains the key value
