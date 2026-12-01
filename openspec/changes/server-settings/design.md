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

### D1 — Crates: `clap` + `toml` + `serde` + `url`, not `confique`/`figment`/`config`
`clap` for `--config` only; `toml` + `serde` for the file layer; `url` for the spec's http/https criterion (hand-rolled scheme checks parse incorrectly on edge cases); `Secret` local (D2).
*Implementation-time revision:* the survey's first pick, the `config` crate, was tried and dropped. Its error display renders its own context for parse/type failures; spec req 4 requires errors that provably never contain key values, which needs byte-exact control over every error string — a two-layer ladder needs no merge engine anyway. `config` may re-enter when the env layer adds merge ergonomics worth the auditability loss; revisit then. `confique` (active, typed-derive) was the runner-up; its file support rides a companion crate (`serfig`) and its built-in ladder bakes the layer set into the derive — the hand-rolled resolver keeps the layer list visible at the call site. `figment` is dormant (2024-05), rejected. Survey sources: crates.io freshness check + rust-cli-recommendations + config-loading best-practice docs, 2026-12-01.
*Versions pinned at implementation from docs.rs; not asserted here.*

### D2 — Secret as a local `SecretString` newtype
`settings::Secret` wraps `String`; implements `Debug` as `Secret([REDACTED])`, no `Display`, no `Serialize`; plaintext only via explicit `expose()` at the (future) call site. Chosen over `secrecy` crate (dormant since 2024-10; our needs are 20 lines and two tests). Spec requirement "secrets never leak" is then enforced by the type system.

### D3 — Resolve signature and the compiled-defaults table
`resolve(file_selection: FileSelection) -> Result<Settings, SettingsError>`, hand-rolled two layers per D1: resolve the path (`FileSelection::Default` = cwd `volhv.toml` if present; `Explicit` must exist), read the file into `RawFile` (syntax gate first: parse to `toml::Value`, then shape into raw-value fields with unknown keys *collected* via serde-flatten — `deny_unknown_fields` is incompatible with flatten and aborts at first error, while collection feeds the all-violations-at-once requirement), then check each field (stringness; `url` via the `url` crate, storing the normalized string so the stored value is the validated one; non-empty key → `Secret`) falling back to the compiled-defaults table. A future env layer is another read step feeding the same violation-collecting checks between file and the (future) CLI-value layer. Every error message is a template synthesized in this module — parse failures carry only path + line/character column, never a library error Display, because toml/serde messages echo source values.

| setting | compiled default | rationale |
|---------|------------------|-----------|
| `llm.url` | `https://ai.kido.ws/v1` | operator's endpoint embedded in the binary (survey tip: embedded defaults double as the example); a personal harness starts zero-config |
| `llm.model_id` | `Qwen3.8-Flash-Next` | same |
| `llm.key` | absent | secrets are never compiled in |

Endpoint and model id are not secrets (they appear throughout these docs); nothing dangerous gets a default.

### D4 — Workspace layout
Cargo workspace at root; crate `server/` holds the binary `volhv`: `main.rs` (parse args → resolve → dispatch), `settings/` (mod: types, resolve, tests), `commands/settings_show.rs`. File format TOML, matching the ecosystem convention for Rust apps and the block-graph docs. `volhv.example.toml` committed (with the test endpoint `https://ai.kido.ws/v1`, model `Qwen3.8-Flash-Next`, `key = "sk-placeholder"`); real `volhv.toml` is gitignored — the placeholder key is a test value, so committing it in the *example* is safe; anything else must never be.

## Risks / Tradeoffs

- [Env-var layer deferred means deployment story is "a file exists where you run"] → documented; adding a `VOLHV_`-prefixed env read later is additive per D3, no migration.
- [`settings show` redaction is the only *tested* leak surface; future `tracing` fields could bypass it] → D2 makes `{settings:?}` safe; leak tests assert on `Debug` of the whole `Settings`, not just the show command.
- [Self-synthesized messages mean no crate gives us errors for free — each future layer must add its own sanitized validation path] → the template pattern is established in `settings/` (name the setting, never the value; position-only parse errors); audit surface is one module.
- [Placeholder key committed in example file could normalize committed keys] → example file carries a header comment: placeholder only; real keys go in the gitignored `volhv.toml`.
- [The gitignored `volhv.toml` will hold a real secret in a plain file] → single-operator box, file perms are the operator's; a world-readable-file warning at startup is cheap hardening for a later change.

## Migration Plan

Greenfield: `cargo init` the workspace, ship, run. Rollback = delete the crates; no state anywhere.

## Open Questions

- Exact default file discovery order when user-scoped config is added later (cwd vs XDG precedence) — deferred with that layer; does not affect this change.
- Whether `settings show` grows a `--reveal` for the key — decision belongs to the first change that needs it.
