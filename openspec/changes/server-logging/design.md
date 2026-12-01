# Design

## D1 — Facade: `tracing`, not `log`

The chosen stack emits `tracing` natively at every layer we are committed to: axum logs rejections as tracing events (0.8.x, default-on feature), `tower-http` `TraceLayer` is tracing-only (0.7.x), and sqlx 0.9 logs statements as tracing events with target `sqlx::query` (fields `db.statement`, `elapsed`; sources: docs.rs pages for these versions, read 2026-12-01). A `log`-facade subscriber would be deaf to all of them. Residual `log`-only dependencies are bridged via `tracing-log`: the subscriber-composition `init` call installs the `LogTracer` itself (tracing-subscriber default feature `tracing-log`) — a manual `LogTracer::init()` beforehand is NOT benign: the built-in install then receives `SetLoggerError` and `init()` panics (caught live at implementation).

Rejected: `log` + `env_logger`/`fern`/`flexi_logger` (wrong side of the 2026 divide); `dispatch` (mcer12) — repository is 404, never published to crates.io; vapor.

## D2 — Human rendering: two fmt layers, no JSON

One registry, one filter, per-layer writers (the documented composition): stderr layer in `full` format with ANSI **only when stderr is a terminal and no non-empty `NO_COLOR` is set** (empty `NO_COLOR` does not suppress, per NO_COLOR.org) — ANSI is not auto-stripped per writer, so the file layer explicitly disables it (`with_ansi(false)`). File layer uses `compact` format: one line per event, grep- and `tail`-friendly. Structured context uses tracing fields, which the human formatter renders inline (`request{method=GET}` style) — the official middle ground between prose and JSON.

Rejected: JSON layer (explicit non-goal for this change — no pipeline to consume it); `pretty` (multi-line columnar output is pleasant on a terminal, hostile in a file). Timestamps: the fmt default timer (UTC) — stable for grepping, clock-drift-free; revisit only if the operator asks for local time.

## D3 — Directive sourcing: settings as base, `RUST_LOG` as hatch

The base directive string comes from `resolve()` (defaults `"info"` < `[log].directive`), keeping the single-resolver rule intact. The directive is a full comma-separated **multi-directive** string, handled by `EnvFilter::try_new(resolved)`; the builder's `with_default_directive` takes a single `Directive` only and cannot express it. At init the filter is chosen: a present, **non-blank** `RUST_LOG` (blank = empty, whitespace-only, or separators only — `EnvFilter` would otherwise parse it into a valid accept-nothing filter and silence the server) is tried through `EnvFilter::try_from_default_env()` and, if valid, replaces the configured directive wholesale (documented override semantics) — otherwise fall back to `try_new(resolved)` (`should_use_env` + `select_filter`, whose arms are unit-tested directly). The env read happens through the filter's own machinery, not in our code, so no scattered `env::var`. Validation: the same `try_new` must succeed at resolution time; a failure is a settings error naming `log.directive` through the existing error-template discipline — key and rule only, never the configured value.

Rejected: `with_default_directive` seeding (single-directive only — review round 1 caught the mismatch); config-only with no env hatch (loses the ecosystem-standard `RUST_LOG=volhv=trace` reflex); env-only (violates the settings contract).

## D4 — Rotation and retention are explicit, never implicit

`RollingFileAppender::builder()` with `.rotation(Rotation::DAILY)`, `.max_log_files(keep)` and `.latest_symlink("log.latest")`, built against the target directory — the `rolling::daily` helper function does not expose retention or symlink controls. Docs fact: default retention keeps files **forever** — keep-N only prunes when set, which is why `keep` is a real setting (default 14) rather than a policy footnote. The directory is created **at resolution** (`create_dir_all` + a sentinel write probe — `create_dir_all` returns `Ok` for an existing but unwritable directory, so the probe is what makes "cannot be used as a directory" true at validation; the sentinel is opened `create_new`/O_EXCL so a planted symlink is unlinked, never followed, with a bounded unlink-retry loop for concurrent probes; failure maps to a `log.path` violation naming the key — this is what catches e.g. `/proc/...` paths and chmod-000 dirs); a relative `path` anchors at the process working directory, consistent with the config-file default (`cwd.join("volhv.toml")` in `settings::resolve_at`), which puts path errors in the same fail-fast violation batch as everything else instead of surfacing mid-run. `logging::init` accordingly returns a `Result<Option<WorkerGuard>, InitError>`; residual I/O failures at subscriber construction are reported through the same startup `eprintln!` path, never a panic.

## D5 — Panics: `tracing-panic`, not `color-eyre`

A panic is recorded as an error-level tracing event carrying the active span context, so it lands in the same file the operator already reads — "the crash is a log line." `color-eyre` remains the CLI-banner choice and prints only to the terminal; `human-panic` is end-user CLI shaped. The crate's hook does NOT delegate afterwards: installation follows the documented wrap pattern — `take_hook()`, then a hook that emits `tracing_panic::panic_hook` and calls the previously-taken hook, preserving the standard stderr message, exit/abort behavior, and `RUST_BACKTRACE`.

## D6 — File writes: lossless backpressure on a dedicated thread

File sink behind the non-blocking appender in **backpressure** mode — set **explicitly**, because the crate default is **lossy** (`NonBlockingBuilder` docs: full queue drops silently; implement via `NonBlockingBuilder::default().lossy(false).finish(appender)`). Under a full queue, writers then wait rather than silently dropping lines — for a single-operator server, a missing line is worse than a stall. This also keeps blocking file I/O off async worker threads (the documented concern; the appender's worker thread is the sanctioned pattern). `init` returns `Option<WorkerGuard>` — `None` when the file sink is off (`WorkerGuard` exists only for a constructed `non_blocking` writer); `main` holds it in a named binding to end of `main`, so queued lines flush at exit. A dropped guard **does** flush what is already queued but kills the writer thread — every later diagnostic is silently lost — so the real hazard is early drop, not lost flush, and binding to `_` is forbidden. The lifetime witness must therefore be a diagnostic emitted **after `init` returns**: `main` logs a command-start `info` event, and its presence in the dated file proves the guard lived for the whole command (a guard dropped inside `init` flushes its own queue but the dead worker misses this one).

## D7 — Forward compatibility with the server change

No HTTP code here; the conventions are what the server change consumes: request spans at debug / failures at error are already `tower-http` defaults, so the future default directive becomes `info,tower_http=debug,axum::rejection=trace` — a one-line change to the compiled default. sqlx slow statements log at WARN, audible at the `info` default without any wiring; ordinary statement chatter is debug and stays silent. Forward convention for the streaming era (D6's `lossy(false)` turns a saturated queue into a writer stall): **no per-token diagnostics** — token-level visibility comes from counters or one span per request at trace level, with `directive` as the cost dial; revisit lossy-vs-stall only when the streaming change needs it.

## Risks

- **Global-subscriber init happens once per process** → unit tests must not call `init`; testable logic (resolution, defaults, validation) lives in `settings`, sink behavior is proven by CLI-level probes, and any in-process assertions use buffer layers against local dispatchers.
- **Directive grammar is a parsing dependency**: the exact accepted syntax is pinned by the crate version at implementation time; the example file will show only syntax verified against that version.
- **File sink turns CLI commands into log writers**: with `path` set, even `settings show` creates a dated file. Accepted: consistent with "every diagnostic reaches configured destinations"; stdout stays clean.
- **Created log directory can survive an aborted startup**: `create_dir_all` runs inside validation, so a config whose ONLY problem is, say, a bad `url` still leaves the (empty) log directory behind. Accepted residue; cleanup-on-abort would mean tracking what we created.

## Open questions

- Should `keep` bound total size instead of file count when answers arrive from real usage? Count is the documented primitive; revisit only if daily files prove huge.
- journald socket transport (`tracing-journald`) is a natural drop-in layer for a systemd unit — deferred with deployment, not designed here.
