# Design

## Context

Greenfield: no Cargo project exists; this change creates it. See `proposal.md` — Why. Constraints from the ecosystem survey (crates.io + rust-cli config recommendations, read 2026-12-01): precedence conventions, secrets out of argv, one resolve function, fail-fast before any side effects. The full server chain (env layer, CLI value flags, XDG user file) was consciously deferred by the operator — this design must not foreclose it.

## Goals / Non-Goals

**Goals:**
- One `resolve()` producing a typed, validated `Settings`; nothing else reads files or `std::env`.
- Secret-safe by type, not by discipline: redaction survives `{:?}` anywhere in future code.
- A workspace layout that the block-graph backend will grow into.

**Non-Goals:**
- Environment variables, value-level CLI flags, user-scoped config — deferred layers, not rejected.
- Hot reload, remote config, secret managers.
- Any DB, HTTP, or LLM code.

## Decisions

### D1 — Crate: `config` + `clap`, not `confique`/`figment`
`config` (active as of 2026-09): layered sources with the exact `defaults < file` recipe; `clap` for `--config` only. `confique` (active, typed-derive) was the runner-up; its file support rides a companion crate (`serfig`) and its fixed `defaults < file < env < overrides` ladder hardcodes layers we deferred — `config`'s explicit layer list makes the deferrals visible. `figment` is dormant (2024-05), rejected. Survey sources: crates.io freshness check + rust-cli-recommendations + config-loading best-practice docs, 2026-12-01.
*Versions pinned at implementation from docs.rs; not asserted here.*

### D2 — Secret as a local `SecretString` newtype
`settings::Secret` wraps `String`; implements `Debug` as `Secret([REDACTED])`, no `Display`, no `Serialize`; plaintext only via explicit `expose()` at the (future) call site. Chosen over `secrecy` crate (dormant since 2024-10; our needs are 20 lines and two tests). Spec requirement "secrets never leak" is then enforced by the type system.

### D3 — Resolve signature anticipates the deferred layers
`resolve(cli_overrides: CliSelection) -> Result<Settings, SettingsError>` where internally: `Config::builder().add_source(defaults_layer).add_source(file_layer).build()`. A future env layer is one `add_source` inserted between file and the (future) CLI-value layer — precedence discussion of the explore phase is recorded in the function's comment ladder. Errors collect all violations (never partial secrets) and name each setting.

### D4 — Workspace layout
Cargo workspace at root; crate `server/` holds the binary `volhv`: `main.rs` (parse args → resolve → dispatch), `settings/` (mod: types, resolve, tests), `commands/settings_show.rs`. File format TOML, matching the ecosystem convention for Rust apps and the block-graph docs. `volhv.example.toml` committed (with the test endpoint `https://ai.kido.ws/v1`, model `Qwen3.8-Flash-Next`, `key = "sk-placeholder"`); real `volhv.toml` is gitignored — the placeholder key is a test value, so committing it in the *example* is safe; anything else must never be.

## Risks / Tradeoffs

- [Env-var layer deferred means deployment story is "a file exists where you run"] → documented; adding `Environment::prefixed("VOLHV_")` later is additive per D3, no migration.
- [`settings show` redaction is the only *tested* leak surface; future `tracing` fields could bypass it] → D2 makes `{settings:?}` safe; leak tests assert on `Debug` of the whole `Settings`, not just the show command.
- [`config` crate errors are low-provenance ("missing field url") ] → resolver wraps them with source + path context; acceptable vs. figment's stagnation.
- [Placeholder key committed in example file could normalize committed keys] → example file carries a header comment: placeholder only; real keys go in the gitignored `volhv.toml`.

## Migration Plan

Greenfield: `cargo init` the workspace, ship, run. Rollback = delete the crates; no state anywhere.

## Open Questions

- Exact default file discovery order when user-scoped config is added later (cwd vs XDG precedence) — deferred with that layer; does not affect this change.
- Whether `settings show` grows a `--reveal` for the key — decision belongs to the first change that needs it.
