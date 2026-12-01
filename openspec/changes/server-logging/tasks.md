# Tasks

## 1. Dependencies

- [ ] 1.1 Add `tracing`, `tracing-subscriber` (features `env-filter`, `ansi`, `time`), `tracing-appender`, `tracing-log`, `tracing-panic` to `server`; pin exact versions from crates.io as of today and record the check date in the `Cargo.toml` comment (house pattern). Verify: `cargo build` succeeds.
- [ ] 1.2 `cargo tree` sanity: exactly one `tracing-core` version resolved across the set. Verify: `cargo tree -d` prints no `tracing-core` duplicates.

## 2. Settings: `[log]` section

- [ ] 2.1 Extend the settings schema with `[log]` (`directive` String default `"info"`, `path` Option<PathBuf> default None, `keep` default 14) resolved through the existing defaults < file flow. Verify: absent-section test asserts defaults + file sink off; set-section test asserts values pass through.
- [ ] 2.2 Directive validation at resolution time via `EnvFilter::try_new` (accepts the comma-separated multi-directive form); failure maps to a violation naming `log.directive` per the existing template discipline (key + rule only, never the configured value). Verify: unit test `"volhv=verbose"` fails naming the key; `"volhv=debug,tower_http=debug"` passes.
- [ ] 2.3 `keep < 1` fails with a key-named violation; `path` validation runs `create_dir_all` at resolution so unusable or uncreatable locations (existing regular file, path under `/proc`) map to a `log.path` violation. Verify: unit tests for all three cases, and that co-occurring violations are reported in one startup failure (batch discipline).
- [ ] 2.4 Existing secret-leak guarantees unaffected. Verify: the sentinel-key tests still pass; `settings show` stdout byte-identical to before for a config without `[log]` AND free of any `[log]`-derived lines with `[log]` set (no display surface is added).

## 3. Logging module

- [ ] 3.1 `logging::init(&Settings) -> Result<WorkerGuard, InitError>`: LogTracer bridge (idempotent); filter = `EnvFilter::try_from_default_env()` (valid `RUST_LOG` overrides wholesale), else `EnvFilter::try_new(resolved directive)`; stderr layer `full` + ANSI iff terminal and `NO_COLOR` unset. Verify: compiles; a local-dispatcher test renders an event and asserts timestamp/level/target/message appear.
- [ ] 3.2 File layer when `path` set (directory already validated/created at resolution): `RollingFileAppender::builder().rotation(Rotation::DAILY).max_log_files(keep).latest_symlink("log.latest").build(dir)` behind non-blocking backpressure, `with_ansi(false)`, `compact` format. Verify: tempdir probe test — a dated file and `log.latest` exist after a logged event and guard drop.
- [ ] 3.3 Install `tracing-panic` hook in `init`. Verify: a thread-scoped test with a buffer-layer dispatcher panics and the captured output contains an error event with the panic message (if the hook proves global-only, replace with a documented manual probe in 5.1 and tick accordingly).
- [ ] 3.4 `WorkerGuard` returned, never dropped inside `init`. Verify: clippy `-D warnings` clean.

## 4. Wiring

- [ ] 4.1 `main`: `logging::init(&settings)` immediately after successful `resolve()`, before command dispatch; `Ok(guard)` binds it to a named `_guard` held to end of `main`, `Err` reports via the existing startup `eprintln!` path and exits 1. Verify: malformed-config run writes no log file and exits 1; `path` pointing into a read-only location exits 1 with a named-key error, no panic.
- [ ] 4.2 `volhv.example.toml`: commented `[log]` section showing `directive`, `path`, `keep` with default values and a syntax example verified against the pinned crate. Verify: example file parses as valid config (test).

## 5. End-to-end probes and close-out

- [ ] 5.1 CLI probes with a fixture config setting `path` to a temp dir: (a) `settings show` stdout clean, dated file + `log.latest` exist, file has zero ESC bytes; (b) `NO_COLOR`/redirected stderr has no escape codes; (c) `RUST_LOG` override raises chatter observably; (d) invalid directive exits 1 naming `log.directive`; (e) panic probe (temporary `panic!("LOGPANIC")` behind an env-guarded line, removed after) lands `LOGPANIC` in the dated file. Verify: each asserted by shell check; (e)'s probe code fully reverted (`git diff` empty after).
- [ ] 5.2 Close-out: `cargo fmt --check`, `cargo clippy --workspace -- -D warnings`, `cargo test --workspace` green, `openspec validate server-logging --strict` passes. Verify: command output.
