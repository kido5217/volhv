# settings Specification (delta)

## ADDED Requirements

### Requirement: Database section resolves with a safe default
The settings schema SHALL define a `[database]` section with a `url` key carrying the compiled default `sqlite://./dev.db`, resolved through the existing layers and forming the single location source for the block store.

#### Scenario: Absent section falls back to default
- **WHEN** no `[database]` section appears in any source
- **THEN** resolution succeeds and the database url is the compiled default

#### Scenario: Section value reaches the application
- **WHEN** the config file sets `url` under `[database]`
- **THEN** resolution succeeds and yields exactly that value

### Requirement: Database url shape validation fails fast
At resolution time the server SHALL reject a `database.url` that is empty — including the prefix-only value `sqlite://`, whose path part is empty — carries a scheme other than the supported storage scheme (`sqlite`), or contains raw or escaped whitespace or control characters. Violations SHALL join the existing batch of key-named startup errors, and no error SHALL print file contents or secret values.

#### Scenario: Unsupported scheme names the key
- **WHEN** the config file sets `database.url = "postgres://h/db"`
- **THEN** startup fails with an error naming `database.url` and stating the scheme name only, without echoing the rest of the value

#### Scenario: Empty url rejected
- **WHEN** the config file sets `database.url = ""`
- **THEN** startup fails with an error naming `database.url`

#### Scenario: Prefix-only url rejected
- **WHEN** the config file sets `database.url = "sqlite://"`
- **THEN** startup fails with an error naming `database.url`

#### Scenario: Hidden characters rejected
- **WHEN** the config file sets a `database.url` containing a whitespace or control character, raw or escaped
- **THEN** startup fails with an error naming `database.url` and the value never resolves to a path the operator did not write

### Requirement: Database location usability probed only for supplied values
When the config file supplies `database.url`, the server SHALL additionally require its location to be usable — the parent directory satisfying the same create-and-write-probe rule as `log.path` — and SHALL fail startup naming the key otherwise. The compiled default SHALL NOT be probed at resolution: defaults must not make an unrelated command (or a read-only working directory) fail before anything opens the store.

#### Scenario: Unwritable supplied location names the key
- **WHEN** the config file sets `database.url` to a path whose parent directory cannot be created or written
- **THEN** startup fails with an error naming `database.url`

#### Scenario: Read-only working directory with no config resolves
- **WHEN** the server resolves settings with no `[database]` section in any source and the working directory is not writable
- **THEN** resolution succeeds and the database url is the compiled default
