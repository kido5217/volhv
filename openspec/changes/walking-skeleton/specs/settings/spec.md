# settings Specification (delta)

## ADDED Requirements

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
