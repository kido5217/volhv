# logging Specification

## Purpose

Defines how the volhv server process emits diagnostics: human-readable log lines, where they go, which levels are audible, and what happens to crashes — such that an operator can read the logs with ordinary text tools.

## ADDED Requirements

### Requirement: Diagnostics initialize once before any command runs
The process SHALL initialize diagnostics exactly once, immediately after settings resolution succeeds and before any command handler executes, so that every later diagnostic reaches the configured destinations. Failures of settings resolution itself SHALL continue to be reported directly to the operator's terminal, since logging is not yet available at that point.

#### Scenario: Startup failure precedes logging availability
- **WHEN** settings resolution fails (e.g. malformed config file)
- **THEN** the error reaches stderr and the process exits nonzero without ever writing to a log file

#### Scenario: Post-init diagnostics reach the file
- **WHEN** a command emits any diagnostic after initialization has completed and the process then exits normally with `path` set
- **THEN** that diagnostic appears in the dated log file

### Requirement: Human-readable lines on the terminal stream
Diagnostics SHALL render as human-readable lines carrying timestamp, level, source target, message, and any structured key/value fields inline. They SHALL never be written to stdout — command output and diagnostics stay on separate streams. Color and other terminal escape codes SHALL appear only when the destination is an interactive terminal and the environment has not requested their suppression (a non-empty `NO_COLOR`).

#### Scenario: Command output stays clean
- **WHEN** a command writes results to stdout while also logging diagnostics
- **THEN** stdout contains only command output; all log lines appear on stderr

#### Scenario: Piped output is code-free
- **WHEN** stderr is redirected to a file or pipe, or `NO_COLOR` is set to a non-empty value
- **THEN** log lines contain no escape sequences

### Requirement: Opt-in file log without escapes, rotating daily
When the resolved log path is set, the process SHALL write the same diagnostics into a file in that directory, without terminal escape codes, in a dated file that rolls over at day boundaries. Log writes SHALL not block command progress, except that a write MAY wait rather than drop a line when the write queue is saturated. On normal process exit, already-queued lines SHALL be flushed.

#### Scenario: File sink follows configuration
- **WHEN** the server starts with `path` set, runs, and exits normally
- **THEN** a dated log file exists in the directory, and the file contains the same events that went to stderr (their messages, levels, and fields) with no escape sequences; line layouts between the two streams MAY differ

#### Scenario: Sink stays off when unset
- **WHEN** the resolved log path is unset
- **THEN** no file is created in any directory

### Requirement: File logs have bounded retention and a stable latest link
At most `keep` dated log files SHALL be retained, oldest removed on rollover, and a stable `log.latest` link in the same directory SHALL always point at the newest file.

#### Scenario: Retention prunes oldest
- **WHEN** rollover occurs while more than `keep` dated files exist
- **THEN** the oldest dated file is deleted and no more than `keep` remain

#### Scenario: Latest link follows the rollover
- **WHEN** a new dated file becomes active
- **THEN** `log.latest` resolves to it

### Requirement: Directive-based level filtering
The audible levels SHALL be determined by the resolved directive, with per-target overrides supported. At the default directive, ordinary per-statement database chatter and per-request routine lines SHALL be inaudible while warnings and errors — including slow-statement warnings emitted by dependencies — SHALL be audible.

#### Scenario: Default quiets chatter but keeps warnings
- **WHEN** the process runs at default levels and a dependency logs an ordinary statement at debug and a slow statement at warning
- **THEN** only the warning appears in the output

#### Scenario: Target-scoped tuning
- **WHEN** the directive enables debug for one dependency target only
- **THEN** that target's debug lines appear while everything else keeps its default level

### Requirement: Environment escape hatch with defined fallback
When the environment variable `RUST_LOG` is present, non-blank, and valid it SHALL override the configured directive wholesale as a temporary debugging hatch; when present but invalid it SHALL leave the configured directive in effect; when present but blank (empty, whitespace-only, or containing only separators) it SHALL behave exactly as if absent — a set-to-nothing variable must not silence the server.

#### Scenario: Environment overrides configuration
- **WHEN** the config file sets a quiet directive and `RUST_LOG` sets a verbose one
- **THEN** the verbose levels take effect

#### Scenario: Invalid environment value falls back to configuration
- **WHEN** `RUST_LOG` contains an unparsable value and the config sets a valid directive
- **THEN** the configured directive governs and startup succeeds

#### Scenario: Blank environment value behaves as absent
- **WHEN** `RUST_LOG` is set to an empty string and the config sets a valid directive
- **THEN** the configured directive governs and startup succeeds

### Requirement: Whitespace padding never changes directive meaning
Directive input from either entrance — resolved config value and `RUST_LOG` — SHALL be normalized before parsing: each comma segment edge-trimmed, text before `=` or `[` and after `=` trimmed (bracketed interior untouched), empty segments dropped; the normalized form is stored and built from. A padded directive SHALL behave exactly like the same directive unpadded — padding SHALL never produce an accept-nothing filter that silences all diagnostics.

#### Scenario: Padded segment start behaves like the unpadded one
- **WHEN** the config file sets `log.directive = "info "`
- **THEN** resolution stores `info`, startup succeeds, and info-level diagnostics are audible

#### Scenario: Padded separator behaves like the unpadded one
- **WHEN** the config file sets `log.directive = "volhv =debug"`
- **THEN** resolution stores `volhv=debug` and debug events for `volhv` are audible (never a dark target filter matching `"volhv "`)

#### Scenario: Padded bracket prefix behaves like the unpadded one
- **WHEN** the config file sets `log.directive = "info, volhv [server]=debug"`
- **THEN** the span-scoped override takes effect exactly like `"volhv[server]=debug"`, and padding after `]` remains a loud parse failure rather than a silently dead directive

#### Scenario: Padded multi-directive form works as written
- **WHEN** the config file sets `log.directive = "info , volhv=debug"`
- **THEN** resolution succeeds and the effective filter equals that of `"info,volhv=debug"`

#### Scenario: Padded environment override carries the unpadded meaning
- **WHEN** the config sets a `warn` directive and `RUST_LOG` is `" info"`
- **THEN** info-level diagnostics are audible (the override governs, not a silent no-op filter)

### Requirement: Crashes are recorded in the same diagnostics stream
Once diagnostics are initialized, a thread panic SHALL be recorded as an error-level diagnostic containing the panic message and the diagnostic context active at the panic point, reaching all configured destinations, before the process continues with the standard default panic behavior (stderr message, `RUST_BACKTRACE` respected). Panics before initialization follow the default behavior only, with no log-file obligation.

#### Scenario: Panic lands in the file
- **WHEN** a panic occurs while a file sink is configured
- **THEN** the dated log file contains an error line with the panic message before the process terminates
