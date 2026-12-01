# Proposal

## Why

The server has no logging substrate — one `eprintln!` is the entire output story. Every module that lands next (HTTP server, streaming, sync, LLM calls) will emit diagnostics, and the axum/tower-http/sqlx stack we are committed to emits its own diagnostics as `tracing` events natively. The logging convention should be laid down once, now, against settings resolution that already exists, rather than accreted per-module.

## What Changes

- Adopt the `tracing` facade + `tracing-subscriber` (human-readable fmt layers, whose default `tracing-log` feature carries the log bridge) + `tracing-appender` (non-blocking rolling file) + `tracing-panic` (panics recorded as log events). No JSON logging; no log pipeline.
- New `logging` capability: one init point, layered human sinks (stderr with color; optional file without ANSI), level filtering driven by a directive string with `RUST_LOG` as a one-off override hatch, daily file rotation with keep-N pruning and a `log.latest` symlink, panics written into the same stream.
- Modified `settings` capability: a `[log]` section (`directive`, `path`, `keep`) resolved through the existing `resolve()` ladder with fail-fast validation consistent with the established error discipline; the existing fail-fast requirement is modified to pin dotted-path naming (`log.kepp`) for unknown keys inside nested sections.
- `main` calls `logging::init` once after settings resolution; startup-failure reporting stays on `eprintln!` by design (logging is not yet up when resolution fails).

Deliberately out of scope (arrives with the server change): request spans / `tower-http` `TraceLayer` wiring, `axum::rejection` directives, journald transport, runtime filter reload.

## Capabilities

### New Capabilities
- `logging`: how the server process emits human-readable diagnostics — subscriber init, sink selection and formatting, level filtering precedence, file rotation/retention, and panic capture.

### Modified Capabilities
- `settings`: gains the `[log]` section — keys, defaults, and validation surfaced through the same two-layer (defaults < file) resolution and fail-fast rules as the existing keys.

## Impact

- New dependencies in `server`: `tracing`, `tracing-subscriber` (env-filter, ansi; the `tracing-log` bridge rides its default features), `tracing-appender`, `tracing-panic` — versions pinned from crates.io at implementation time.
- `server/src/main.rs`: init call after `resolve()`; existing `eprintln!` error path retained.
- `server/src/settings`: `[log]` section types, defaults, validation.
- New `server/src/logging.rs`.
- `volhv.example.toml`: `[log]` section with defaults commented.
- `flake.nix`: add `pkgs.util-linux` (provides `script`) to devShell packages — probe 5.1(b) needs a pty.
- No database, no CLI surface changes (`--config` unchanged); stdout of `settings show` must stay clean — diagnostics go to stderr/file, never stdout, and `[log]` values gain no display surface (show output unchanged for every config).
