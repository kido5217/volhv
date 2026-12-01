# Spec Delta

## MODIFIED Requirements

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
