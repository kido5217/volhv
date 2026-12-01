# Design

## D1 — Facade: `tracing`, not `log`

The chosen stack emits `tracing` natively at every layer we are committed to: axum logs rejections as tracing events (0.8.x, default-on feature), `tower-http` `TraceLayer` is tracing-only (0.7.x), and sqlx 0.9 logs statements as tracing events with target `sqlx::query` (fields `db.statement`, `elapsed`; sources: docs.rs pages for these versions, read 2026-12-01). A `log`-facade subscriber would be deaf to all of them. Residual `log`-only dependencies are bridged via `tracing-log`'s `LogTracer::init`.

Rejected: `log` + `env_logger`/`fern`/`flexi_logger` (wrong side of the 2026 divide); `dispatch` (mcer12) — repository is 404, never published to crates.io; vapor.

## D2 — Human rendering: two fmt layers, no JSON

One registry, one filter, per-layer writers (the documented composition): stderr layer in `full` format with ANSI **only when stderr is a terminal and `NO_COLOR` is unset** — ANSI is not auto-stripped per writer, so the file layer explicitly disables it (`with_ansi(false)`). File layer uses `compact` format: one line per event, grep- and `tail`-friendly. Structured context uses tracing fields, which the human formatter renders inline (`request{method=GET}` style) — the official middle ground between prose and JSON.

Rejected: JSON layer (explicit non-goal for this change — no pipeline to consume it); `pretty` (multi-line columnar output is pleasant on a terminal, hostile in a file).

## D3 — Directive sourcing: settings as base, `RUST_LOG` as hatch

The base directive string comes from `resolve()` (defaults `"info"` < `[log].directive`), keeping the single-resolver rule intact. At init, the filter is built with EnvFilter's builder: `with_default_directive` seeded from the resolved string via `parse()`, `from_env_lossy()` for the override — the env read happens inside the filter builder, not in our code, so no scattered `env::var`. Validation: the directive is parsed at resolution time; a parse failure is a settings error naming `log.directive` through the existing error-template discipline.

Rejected: config-only with no env hatch (loses the ecosystem-standard `RUST_LOG=volhv=trace` reflex); env-only (violates the settings contract and would be invisible to `settings` visibility later).

## D4 — Rotation and retention are explicit, never implicit

`rolling::daily` under the appender builder with `max_log_files(keep)` and `latest_symlink("log.latest")`. Docs fact: default retention keeps files **forever** — keep-N only prunes when set, which is why `keep` is a real setting (default 14) rather than a policy footnote. The directory is created at init; an unusable `path` fails at resolution, not mid-run.

## D5 — Panics: `tracing-panic`, not `color-eyre`

A panic is recorded as an error-level tracing event carrying the active span context, so it lands in the same file the operator already reads — "the crash is a log line." `color-eyre` remains the CLI-banner choice and prints only to the terminal; `human-panic` is end-user CLI shaped. The panic hook delegates to the default hook afterwards, preserving standard exit/abort behavior and `RUST_BACKTRACE`.

## D6 — File writes: lossless backpressure on a dedicated thread

File sink behind the non-blocking appender in **backpressure** mode (default): under a full queue, writers wait rather than silently dropping lines — for a single-operator server, a missing line is worse than a stall. This also keeps blocking file I/O off async worker threads (the documented concern; the appender's worker thread is the sanctioned pattern). `init` returns the `WorkerGuard`; `main` holds it in a named binding so queued lines flush at exit. Explicitly forbidden: binding it to `_` (immediate drop = no flush guarantee).

## D7 — Forward compatibility with the server change

No HTTP code here; the conventions are what the server change consumes: request spans at debug / failures at error are already `tower-http` defaults, so the future default directive becomes `info,tower_http=debug,axum::rejection=trace` — a one-line change to the compiled default. sqlx slow statements log at WARN, audible at the `info` default without any wiring; ordinary statement chatter is debug and stays silent.

## Risks

- **Global-subscriber init happens once per process** → unit tests must not call `init`; testable logic (resolution, defaults, validation) lives in `settings`, sink behavior is proven by CLI-level probes, and any in-process assertions use buffer layers against local dispatchers.
- **Directive grammar is a parsing dependency**: the exact accepted syntax is pinned by the crate version at implementation time; the example file will show only syntax verified against that version.
- **File sink turns CLI commands into log writers**: with `path` set, even `settings show` creates a dated file. Accepted: consistent with "every diagnostic reaches configured destinations"; stdout stays clean.

## Open questions

- Should `keep` bound total size instead of file count when answers arrive from real usage? Count is the documented primitive; revisit only if daily files prove huge.
- journald socket transport (`tracing-journald`) is a natural drop-in layer for a systemd unit — deferred with deployment, not designed here.
