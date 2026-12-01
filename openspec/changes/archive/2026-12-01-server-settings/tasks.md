# Tasks

## 1. Workspace scaffold

- [x] 1.1 Create Cargo workspace at repo root with `server` crate (binary `volhv`, empty `main` printing nothing); `Cargo.lock` lands in this unit's commit. Verify: `nix develop --command cargo build` succeeds and `git status --short` stays free of `target` (already covered by .gitignore `target/`).
- [x] 1.2 Add deps `clap` (derive), `serde` (derive), `toml`, `url` — versions resolved 2026-12-01 and fixed by the committed lockfile (`config` tried and dropped per D1 revision); verify: `cargo tree` shows no duplicate versions of these, and `config` absent.

## 2. Settings types and secret

- [x] 2.1 Implement `LlmSettings { url, model_id, key: Option<Secret> }` and `Settings`; `Secret` newtype per design D2 (redacted `Debug`, no `Display`/`Serialize`, `expose()`); verify: unit tests assert `format!("{:?}", secret)` and `format!("{:?}", settings)` contain no key characters; compile-fail proof optional.
- [x] 2.2 Create `volhv.example.toml` (test endpoint `https://ai.kido.ws/v1`, `model_id = "Qwen3.8-Flash-Next"`, `key = "sk-placeholder"`, header comment: placeholder keys only here) and gitignore `volhv.toml`; verify: `git check-ignore volhv.toml` succeeds.

## 3. Resolver

- [x] 3.1 Implement `resolve()` per design D3 (defaults table included): defaults layer + file layer (`volhv.toml` in cwd, or `--config` path), TOML, all-or-nothing validation collecting every violation; verify: tests use string/temp-file sources — file overrides default; missing default file resolves to built-in defaults; malformed `url` fails; `key = ""` reads as absent; unknown key `modle_id` fails naming the key; non-TOML content fails naming the path; no error ever echoes the key.
- [x] 3.2 Missing-file behavior split per spec: absent default file resolves silently, explicit missing path errors naming the path; verify: two tests assert each branch.

## 4. CLI and settings show

- [x] 4.1 `clap` parser: `volhv [--config <path>] <subcommand>` with subcommand `settings show`; no value-level settings flags; verify: `volhv settings show --help` lists no url/model/key flags (`--config` is the only setting-adjacent option); `volhv --config ./nope.toml settings show` exits nonzero naming the path.
- [x] 4.2 Implement `settings show`: url, model_id, `key: present (redacted) | absent`; verify: e2e test — fixture config with a sentinel key resolved through `resolve_at`, sentinel absent from `Settings` `Debug` and from the `show` render (what the command prints); binary-level run against the example file confirms redaction on real stdout.

## 5. Close-out verification

- [x] 5.1 Full check: `nix develop --command bash -c 'cargo fmt --check && cargo build && cargo test && cargo clippy -- -D warnings'` green; run `cargo run -- --config volhv.example.toml settings show` against the example file and confirm redacted key + test endpoint values appear.

## Workflow follow-up

- Review gate before merge (operator-level AGENTS policy, not an in-repo file); PR, squash-merge.
- Archive the change after implementation merges: sync `settings` delta into `openspec/specs/`.
