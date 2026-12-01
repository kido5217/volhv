# settings

## Purpose

Defines how the server resolves its configuration from layered sources, what the resolved settings contain, and the guarantees around validating and displaying them without leaking secrets.

## ADDED Requirements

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
- **THEN** settings resolve from defaults alone

#### Scenario: Explicit path missing fails loudly
- **WHEN** the server starts with an explicit config path that does not exist
- **THEN** startup fails with an error naming the requested path

### Requirement: Settings surface and validation
Resolved settings SHALL include an LLM section with `url` and `model_id`, and an optional `key`. At resolution time the server SHALL validate that `url` is a valid URL and SHALL fail startup listing every violated rule, without printing secret values. `key` SHALL stay optional at resolution; requiring it is the behavior of making an LLM call, not of loading settings.

#### Scenario: Malformed URL fails startup
- **WHEN** the config file gives `url = "not a url"`
- **THEN** startup fails with an error identifying the `url` setting

#### Scenario: Missing key resolves fine
- **WHEN** no `key` is configured anywhere
- **THEN** resolution succeeds and the key is recorded as absent

### Requirement: Secrets never leak through display surfaces
The API key SHALL never appear in process diagnostics: printing resolved settings, error messages, or usage/help output SHALL NOT contain its value in any form, including debug formatting. Displaying settings SHALL replace the key with a fixed redaction marker and SHALL report only whether a key is present.

#### Scenario: Settings display redacts
- **WHEN** a key is configured and the settings-display command runs
- **THEN** the output contains the url and model_id, reports the key as present, and contains no characters of the key value

#### Scenario: Error near the secret omits it
- **WHEN** resolution fails on any rule and a key was configured
- **THEN** the error message names the failed settings but never contains the key value
