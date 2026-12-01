# settings Specification (delta)

## ADDED Requirements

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
