# Tasks

## 1. Dependencies

- [ ] 1.1 Add `tracing`, `tracing-subscriber` (features `env-filter`, `ansi`, `time`), `tracing-appender`, `tracing-log`, `tracing-panic` to `server`; pin exact versions from crates.io as of today and record the check date in the `Cargo.toml` comment (house pattern). Verify: `cargo build` succeeds.
- [ ] 1.2 `cargo tree` sanity: exactly one `tracing-core` version resolved across the set. Verify: `cargo tree -d` prints no `tracing-core` duplicates.

## 2. Settings: `[log]` section

- [ ] 2.1 Extend the settings schema with `[log]` (`directive` String default `"info"`, `path` Option<PathBuf> default None, `keep` default 14) resolved through the existing defaults < file flow. Verify: absent-section test asserts defaults + file sink off; set-section test asserts values pass through.
- [ ] 2.2 Directive validation at resolution time via `EnvFilter::try_new` (accepts the comma-separated multi-directive form); failure maps to a violation naming `log.directive` per the existing template discipline (key + rule only, never the configured value). Verify: unit test `"volhv=verbose"` fails naming the key; `"volhv=debug,tower_http=debug"` passes.
- [ ] 2.3 `keep < 1` fails with a key-named violation; `path` validation runs `create_dir_all` at resolution so unusable or uncreatable locations (existing regular file, path under `/proc`) map to a `log.path` violation. Verify: unit tests for all three cases, and that co-occurring violations are reported in one startup failure (batch discipline).
- [ ] 2.4 Existing secret-leak guarantees unaffected. Verify: the sentinel-key tests still pass; a committed golden constant captures the pre-change `settings show` stdout and a test asserts equality for a config without `[log]`, and equality with the same golden for a config WITH `[log]` set (no display surface is added).

## 3. Logging module

- [ ] 3.1 `logging::init(&Settings) -> Result<Option<WorkerGuard>, InitError>` (`None` when `path` unset — a guard exists only for a constructed non_blocking writer): LogTracer bridge (idempotent); filter = `EnvFilter::try_from_default_env()` (valid `RUST_LOG` overrides wholesale; invalid falls back to configured), else `EnvFilter::try_new(resolved directive)`; stderr layer `full` + ANSI iff terminal and `NO_COLOR` unset. Verify: compiles; a local-dispatcher test renders an event and asserts timestamp/level/target/message appear.
- [ ] 3.2 File layer when `path` set (directory already validated/created at resolution): `RollingFileAppender::builder().rotation(Rotation::DAILY).max_log_files(keep).latest_symlink("log.latest").build(dir)` behind non-blocking backpressure, `with_ansi(false)`, `compact` format. Verify: tempdir probe test — a dated file and `log.latest` exist after a logged event and guard drop.
- [ ] 3.3 Install the panic hook in `init` via the `take_hook` wrap pattern: log through `tracing_panic::panic_hook`, then call the previously-taken hook (D5). Verify: thread-scoped test with a buffer-layer dispatcher panics and the captured output contains an error event with the panic message, AND a hook installed beneath the wrap is observed running.
- [ ] 3.4 Guard ownership: the `Option<WorkerGuard>` from `init` is owned solely by `main`'s named binding. Verify: the 5.1(a) post-init witness assertion (a guard dropped inside `init` still flushes its own queue but the worker is dead when the witness is written → witness missing from file) plus inspection that nothing drops it.

## 4. Wiring

- [ ] 4.1 `main`: `logging::init(&settings)` immediately after successful `resolve()`, before command dispatch; `Ok(guard)` binds the `Option` to a named `_guard` held to end of `main`, `Err` reports via the existing startup `eprintln!` path and exits 1. Immediately after init, `main` emits the command-start `info` witness event (command name as field; D6, spec scenario "Post-init diagnostics reach the file"). Verify: malformed-config run writes no log file and exits 1; `path` pointing into a read-only location exits 1 with a named-key error, no panic.
- [ ] 4.2 `volhv.example.toml`: commented `[log]` section showing `directive`, `path`, `keep` with default values and a syntax example verified against the pinned crate. Verify: example file parses as valid config (test).

## 5. End-to-end probes and close-out

- [ ] 5.1 CLI probes with a fixture config setting `path` to a temp dir: (a) `settings show` stdout clean, dated file + `log.latest` exist, file contains the command-start witness and zero ESC bytes; (b) redirected stderr has no escape codes (is-terminal branch) AND a `script -qec '<binary> settings show' /dev/null` pty run with `NO_COLOR=1` also shows zero ESC bytes (NO_COLOR branch); (c) a temporary instrumented `debug!` line (env-guarded, reverted after, same pattern as (e)) is absent from the file at defaults but appears under `RUST_LOG=volhv=debug`; (d) invalid directive exits 1 naming `log.directive`; a present-but-invalid `RUST_LOG` with otherwise-valid config exits 0 with the configured directive still governing; (e) panic probe (temporary `panic!("LOGPANIC")` behind an env-guarded line, removed after) lands `LOGPANIC` in the dated file AND the standard panic message still reaches stderr. Verify: each asserted by shell check; (c)/(e) probe code fully reverted (`git diff` empty after).
- [ ] 5.2 Close-out: `cargo fmt --check`, `cargo clippy --workspace -- -D warnings`, `cargo test --workspace` green, `openspec validate server-logging --strict` passes. Verify: command output.
