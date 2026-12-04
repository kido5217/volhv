# settings — llm-turn delta

## MODIFIED Requirements

### Requirement: Fail-fast validation
At resolution time the server SHALL reject a `url` that is not an absolute http/https URL (empty fails), carries userinfo, carries a query or fragment, or contains raw or escaped whitespace or control characters before parsing — per the scenarios below. It SHALL reject config keys the schema does not define, naming each — nested keys by dotted path (e.g. `log.kepp`). Validation SHALL fail startup listing every violated rule at once, without printing secret values.

#### Scenario: Malformed URL fails startup
- **WHEN** the config file gives `url = "not a url"`
- **THEN** startup fails with an error identifying the `url` setting

#### Scenario: URL with credentials fails startup
- **WHEN** the config file gives `url = "https://user:pw@x.test"`
- **THEN** startup fails with an error identifying the `url` setting, and the error does not contain the credential

#### Scenario: URL with a query or fragment fails startup
- **WHEN** the config file gives `url = "http://127.0.0.1:9000/v1?tenant=x"` (or the same URL with a fragment)
- **THEN** startup fails with an error identifying the `url` setting — the request path is appended to the URL whole, so a query would swallow the operation path and misroute every turn

#### Scenario: URL with hidden whitespace or control characters fails startup
- **WHEN** the config file gives a `url` containing a whitespace or control character, raw or escaped (e.g. `url = "https://a.test\n@evil.test/x"`)
- **THEN** startup fails with an error identifying the `url` setting, and the value never resolves to a host the operator did not write

#### Scenario: Unknown key names the key
- **WHEN** the config file contains a settings key the schema does not define (e.g. `modle_id`)
- **THEN** startup fails with an error naming the unrecognized key

#### Scenario: Unknown key inside a nested section names the dotted path
- **WHEN** the config file contains a key the schema does not define under `[log]` (e.g. `kepp`)
- **THEN** startup fails with an error naming `log.kepp`
