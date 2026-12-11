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

#### Scenario: Whitespace-only key means absent
- **WHEN** the config file gives `key = "   "`
- **THEN** resolution succeeds and the key is recorded as absent, and a key with surrounding whitespace resolves with the padding trimmed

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

### Requirement: Database section resolves with a safe default
The settings schema SHALL define a `[database]` section with a `url` key carrying the compiled default `sqlite://./dev.db`, resolved through the existing layers and forming the single location source for the block store. The resolved value SHALL be absolute — a relative path anchored to the working directory captured at resolution, the rule `log.path` uses with `.` (CurDir) components dropped.

#### Scenario: Absent section falls back to default
- **WHEN** no `[database]` section appears in any source
- **THEN** resolution succeeds and the database url is the compiled default's location absolutized against the resolve-time working directory, `sqlite:///<cwd>/dev.db` (this change introduces no display surface for it)

#### Scenario: Relative supplied path is absolutized
- **WHEN** the config file sets `database.url = "sqlite://./dev.db"`
- **THEN** resolution succeeds and the resolved url names the same location with an absolute path

### Requirement: Database url shape validation fails fast
At resolution time the server SHALL reject a `database.url` that is not a string (reporting "expected a string" like every other key), is empty — including the prefix-only value `sqlite://`, whose path part is empty — lacks the required `sqlite://` prefix, contains a control character raw or escaped, or carries leading or trailing whitespace raw or escaped. Violations SHALL join the existing batch of key-named startup errors.

#### Scenario: Schemeless value rejected
- **WHEN** the config file sets `database.url = "./dev.db"`
- **THEN** startup fails with an error naming `database.url` and stating the required `sqlite://` prefix

#### Scenario: Empty url rejected
- **WHEN** the config file sets `database.url = ""`
- **THEN** startup fails with an error naming `database.url`

#### Scenario: Prefix-only url rejected
- **WHEN** the config file sets `database.url = "sqlite://"`
- **THEN** startup fails with an error naming `database.url`

#### Scenario: Control characters rejected
- **WHEN** the config file sets a `database.url` containing a control character, raw or escaped
- **THEN** startup fails with an error naming `database.url` without echoing the value, and the value never resolves to a path the operator did not write

#### Scenario: Non-string url rejected
- **WHEN** the config file sets `database.url = 42`
- **THEN** startup fails with an error naming `database.url` and stating it expected a string

### Requirement: Database path is a literal path
The `database.url` path part SHALL be treated as a literal filesystem path: it SHALL be rejected when it contains `?`, `#`, `%`, or a path part equal to `:memory:`, so no accepted value can be reinterpreted by URL-style parsing at open time; whitespace inside the path SHALL be accepted. The reconstructed absolute value after resolution SHALL satisfy the same checks — a working directory that introduces a rejected character fails startup naming `database.url`.

#### Scenario: Working directory with rejected characters rejected
- **WHEN** a supplied or default `database.url` resolves against a working directory whose path contains `%`, `?`, or `#`
- **THEN** startup fails with an error naming `database.url`

#### Scenario: Interior whitespace accepted
- **WHEN** the config file sets `database.url` to `sqlite://` followed by a writable fixture path containing a space (e.g. `<tempdir>/My Projects/dev.db`)
- **THEN** resolution succeeds and the location is that path

#### Scenario: Query marker rejected
- **WHEN** the config file sets `database.url = "sqlite:///home/me/dev.db?mode=ro"`
- **THEN** startup fails with an error naming `database.url` without echoing the value's remainder

#### Scenario: Percent and fragment characters rejected
- **WHEN** the config file sets a `database.url` whose path part contains `%` or `#`
- **THEN** startup fails with an error naming `database.url`

#### Scenario: In-memory path part rejected
- **WHEN** the config file sets `database.url = "sqlite://:memory:"`
- **THEN** startup fails with an error naming `database.url`

### Requirement: Unsupported-scheme errors echo the scheme token only
An unsupported scheme in `database.url` SHALL produce an error naming `database.url` and quoting only the scheme token, never any other part of the value; no database-key error SHALL print file contents or secret values.

#### Scenario: Unsupported scheme names the key and echoes only the scheme
- **WHEN** the config file sets `database.url = "postgres://user:SENTINEL@h/db"`
- **THEN** startup fails with an error naming `database.url` and the scheme `postgres`, and the value's remainder — including `SENTINEL` — appears nowhere in the output

### Requirement: Database location usability probed only for supplied values
When the config file supplies `database.url`, the server SHALL additionally require its location to be usable — the parent directory satisfying the same create-and-write-probe rule as `log.path` — and SHALL fail startup naming the key otherwise. The compiled default SHALL NOT be probed at resolution: defaults must not make an unrelated command (or a read-only working directory) fail before anything opens the store.

#### Scenario: Unwritable supplied location names the key
- **WHEN** the config file sets `database.url` to a path whose parent directory cannot be created or written
- **THEN** startup fails with an error naming `database.url`

#### Scenario: Read-only working directory with no config resolves
- **WHEN** the server resolves settings with no `[database]` section in any source and the working directory is not writable
- **THEN** resolution succeeds and the database url is the compiled default's location absolutized against the resolve-time working directory

### Requirement: Server section resolves with a safe default
The settings schema SHALL define a `[server]` section with a `listen` key — the bind address for the HTTP/WebSocket server — resolved through the existing layers with the compiled default `127.0.0.1:8765` (loopback: the server never exposes itself on public interfaces unless the operator says so).

#### Scenario: Absent section falls back to loopback default
- **WHEN** no `[server]` section appears in any source
- **THEN** resolution succeeds and the listen address is `127.0.0.1:8765` (this change introduces no display surface for it)

#### Scenario: Section value reaches the application
- **WHEN** the config file sets `listen = "127.0.0.1:9000"` under `[server]`
- **THEN** resolution succeeds and yields exactly that address to the application

### Requirement: Server listen validation fails fast
At resolution time the server SHALL reject a `server.listen` that is not a string (reporting "expected a string"), is empty or whitespace-only, does not parse as a host-port pair, or carries port `0`. Violations SHALL join the existing batch of key-named startup errors without echoing the invalid value.

#### Scenario: Non-string listen rejected
- **WHEN** the config file sets `server.listen = 8765`
- **THEN** startup fails with an error naming `server.listen` and stating it expected a string

#### Scenario: Empty listen rejected
- **WHEN** the config file sets `server.listen = ""`
- **THEN** startup fails with an error naming `server.listen`

#### Scenario: Unparsable address rejected
- **WHEN** the config file sets `server.listen = "localhost:87x"`
- **THEN** startup fails with an error naming `server.listen` without echoing the value

#### Scenario: Zero port rejected
- **WHEN** the config file sets `server.listen = "127.0.0.1:0"`
- **THEN** startup fails with an error naming `server.listen`

### Requirement: Projects section resolves with an empty default
The settings SHALL carry a `projects.roots` list of filesystem paths declaring where projects may be created. With no `projects` section or empty `roots`, the list SHALL resolve to empty — meaning no project path is authorizable — and startup SHALL still succeed (sessions remain usable; only project creation refuses). Each entry SHALL be an absolute path, normalized of trailing separators for comparison purposes; existence of the named directory SHALL NOT be required at resolution.

#### Scenario: Default is empty and startable
- **WHEN** settings contain no projects section
- **THEN** resolution succeeds with an empty roots list and the server starts normally

#### Scenario: Declared roots resolve as given
- **WHEN** the config file declares `projects.roots = ["/srv/work"]`
- **THEN** the resolved value contains exactly that path and the `volhv settings` surface displays it

### Requirement: Projects roots validation fails fast with key-named errors
A `projects.roots` entry that is not a string, not an absolute path, is an empty string, or duplicates another entry after normalization SHALL abort startup naming the dotted key and index without echoing the offending value — the same fail-fast posture and message discipline as other sections.

#### Scenario: Relative root refused at startup
- **WHEN** the config declares `projects.roots = ["work/stuff"]`
- **THEN** startup fails with an error naming `projects.roots[0]` without echoing the value
