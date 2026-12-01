# Proposal

## Why

The repo has no Cargo project yet and no agreed way to give the server its configuration. Before any LLM call, database, or listener exists, there must be one predictable place where settings are resolved and validated — otherwise env reads and file parses scatter through the code and the `key` secret leaks into logs.

## What Changes

- Bootstrap the Cargo workspace and a `server` crate (first code in the repo).
- Add a settings loader: compiled defaults plus a TOML config file; precedence `defaults < config file`. CLI's only role is selecting the file (`--config <path>`); it carries no setting values.
- Settings in scope now: LLM endpoint `url`, `model_id`, optional `key` (required only when an LLM call is made, which is out of scope here).
- Add `volhv settings show`: prints the resolved configuration with the key redacted — the observable deliverable and smoke test.
- Redacted secret handling: the key never appears in `Debug` output, error messages, or help text.
- Deferred deliberately (documented, not built): environment-variable layer, value-level CLI flags, user-scoped (XDG) config, remote/rotated secrets.

## Capabilities

### New Capabilities
- `settings`: resolution, layering, validation, and safe display of server configuration from files and defaults.

### Modified Capabilities
(none — no existing specs; `block-graph-model` is an unarchived draft change, unaffected)

## Impact

- New: `Cargo.toml` (workspace), `server/` crate (`src/main.rs`, `src/settings/`), `volhv.example.toml`, tests.
- Dependencies added: `clap`, `serde`, `toml`, `url` (pinned at implementation; `config` tried and dropped — see design D1); no async runtime or web framework — this binary only resolves and prints settings.
- No database, no HTTP surface, no LLM calls in this change.
