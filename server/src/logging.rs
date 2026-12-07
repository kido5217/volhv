//! Diagnostics substrate (openspec/changes/server-logging).
//!
//! One registry, one filter, per-layer writers (design D2): stderr always,
//! opt-in dated daily file behind a lossless non-blocking worker (D4/D6).
//! Nothing else in the codebase constructs subscribers; modules use the
//! `tracing` macros. `init` runs once from `main`; tests must not call it
//! (global subscriber, one install per process) — they compose local
//! dispatchers from the same layer builders.

use crate::settings::Settings;
use std::io::IsTerminal;
use std::path::Path;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::filter::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::Registry;
use tracing_subscriber::util::SubscriberInitExt;

#[derive(Debug)]
pub struct InitError(String);

impl std::fmt::Display for InitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "logging init failed: {}", self.0)
    }
}

impl std::error::Error for InitError {}

/// A directive string carries no information when every comma-separated
/// segment is blank (covers `""`, `"  "`, `","`, `",,"`). One definition
/// for "blank" at both entrances — config validation and the env hatch
/// (review round 3).
pub(crate) fn all_segments_blank(s: &str) -> bool {
    s.split(',').all(|seg| seg.trim().is_empty())
}

/// Whether `RUST_LOG` should take the override arm. A present-but-blank
/// value (empty, whitespace-only, or separators only) is treated as
/// ABSENT: exactly-empty and separator-only forms would `EnvFilter`-parse
/// into a valid accept-nothing filter, and "variable set to nothing"
/// must not mean "the server goes dark" — the same rule round 1
/// established for the config side (review round 3 F1/F2).
/// Whitespace-only forms would instead FAIL to parse (their segments
/// scan to the parse's Err arm); the blank check here precedes both.
fn should_use_env(raw: Option<&std::ffi::OsStr>) -> bool {
    raw.is_some_and(|v| !all_segments_blank(&v.to_string_lossy()))
}

/// Filter selection per design D3, split so the fallback arm under test
/// IS the production arm (review F3): `None` (no usable `RUST_LOG`) and
/// `Err` (invalid) both fall back; `Some(Ok)` (present, non-blank,
/// valid) overrides wholesale. The configured directive was validated at
/// resolution with the same constructor, so it cannot fail here.
fn select_filter<E>(from_env: Option<Result<EnvFilter, E>>, directive: &str) -> EnvFilter {
    match from_env {
        Some(Ok(filter)) => filter,
        Some(Err(_)) | None => EnvFilter::try_new(directive)
            .expect("log.directive validated at resolution by the same parser"),
    }
}

/// Trim each comma-separated segment so padded forms (`"info "`,
/// `"info, volhv=debug"`) mean what they look like — INCLUDING interior
/// padding around `=` (`"volhv =debug"`), which reaches the same
/// untrimmed slice: target `"volhv "` can never prefix-match, dark.
/// Without this, the crate's `Directive::parse` iterates trimmed
/// segments but slices the UNTRIMMED string, and `"info "` silently
/// parses as a target filter matching nothing — total darkness that
/// validation cannot see. Every inter-token whitespace position is
/// normalized: segment edges, both sides of `=`, the text before `[`.
/// Bracket-inclusive text passes through (quoted field values are data);
/// whitespace after `]` FAILS the parse loudly. Empty segments drop; a
/// fully-blank input yields `""`.
pub(crate) fn canonical_directive(s: &str) -> String {
    s.split(',')
        .map(str::trim)
        .filter(|seg| !seg.is_empty())
        .map(|seg| {
            if let Some(pos) = seg.find('[') {
                // Text before the bracket is a target token — trim it;
                // bracket-inclusive text may hold legitimate whitespace
                // (quoted field values) and passes through.
                let (before, bracketed) = seg.split_at(pos);
                format!("{}{}", before.trim(), bracketed)
            } else if let Some((target, level)) = seg.split_once('=') {
                format!("{}={}", target.trim(), level.trim())
            } else {
                seg.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// The env arm, as `select_filter` input: `None` when absent or blank
/// (blank = absent), `Some(Err(()))` when unusable (non-UTF-8 or
/// invalid — fall back per spec), `Some(Ok)` for a wholesale override.
/// Input is normalized with the same `canonical_directive` the settings
/// layer applies, so `RUST_LOG=" info"` behaves like `"info"`, never
/// like the accept-nothing slice artifact.
fn build_env_override(raw: Option<std::ffi::OsString>) -> Option<Result<EnvFilter, ()>> {
    let raw = raw.filter(|v| should_use_env(Some(v)))?;
    Some(
        raw.to_str()
            .map(|s| EnvFilter::try_new(canonical_directive(s)).map_err(|_| ()))
            .unwrap_or(Err(())),
    )
}

fn build_filter(settings: &Settings) -> EnvFilter {
    select_filter(
        build_env_override(std::env::var_os("RUST_LOG")),
        &settings.log.directive,
    )
}

/// ANSI iff stderr is a terminal and no non-empty `NO_COLOR` is set
/// (design D2; NO_COLOR.org: empty does not suppress). The crate's own
/// NO_COLOR handling only feeds the layer default that `with_ansi`
/// overrides, so this gate is entirely ours.
fn ansi_enabled() -> bool {
    std::io::stderr().is_terminal() && !std::env::var("NO_COLOR").is_ok_and(|v| !v.is_empty())
}

/// The file sink's writer (D4/D6): daily rolling, keep-N pruning,
/// `log.latest` symlink, lossless non-blocking worker (`lossy(false)` is
/// explicit — the bare helper's default drops lines). Returns the
/// `NonBlocking` writer plus its `WorkerGuard`; the caller wraps the writer
/// in its layer and owns the guard's lifetime (D6, task 3.4). Returning the
/// writer, not a pre-typed layer, keeps the layer's subscriber type
/// parameter free at each composition site.
fn build_file_writer(
    dir: &Path,
    keep: usize,
) -> Result<(tracing_appender::non_blocking::NonBlocking, WorkerGuard), InitError> {
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("volhv")
        .max_log_files(keep)
        .latest_symlink("log.latest")
        .build(dir)
        .map_err(|e| {
            InitError(format!(
                "log.path: cannot open log directory {}: {e}",
                dir.display()
            ))
        })?;
    Ok(
        tracing_appender::non_blocking::NonBlockingBuilder::default()
            .lossy(false)
            .finish(appender),
    )
}

/// `take_hook` wrap (D5): `tracing_panic::panic_hook` replaces the default
/// panic output entirely and never delegates, so stderr message and
/// `RUST_BACKTRACE` survive only because we call the previous hook.
fn wrapped_panic_hook() -> Box<dyn Fn(&std::panic::PanicHookInfo) + Send + Sync + 'static> {
    let previous = std::panic::take_hook();
    Box::new(move |info| {
        tracing_panic::panic_hook(info);
        previous(info);
    })
}

/// Install the subscriber (global default) and the panic hook. Returns the
/// file worker's `WorkerGuard` when the file sink is on — `None` when it is
/// off, since a guard exists only for a constructed `non_blocking` writer.
/// `main` holds the guard in a named binding to end of `main` (task 3.4).
pub fn init(settings: &Settings) -> Result<Option<WorkerGuard>, InitError> {
    // The log->tracing bridge is installed by `SubscriberInitExt::init`
    // itself (tracing-subscriber default feature `tracing-log`); a manual
    // LogTracer::init() here would make that built-in install fail with
    // SetLoggerError, which init() panics on (design D1 note).
    let filter = build_filter(settings);
    let base = Registry::default().with(filter).with(
        // with_writer is mandatory: fmt::layer()'s default writer is
        // stdout, and diagnostics must never reach command output.
        tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .with_ansi(ansi_enabled()),
    );

    match &settings.log.path {
        None => {
            base.init();
            // Hook installed only once a subscriber exists to record
            // through (review F4); an init error leaves the default hook.
            std::panic::set_hook(wrapped_panic_hook());
            Ok(None)
        }
        Some(dir) => {
            let (writer, guard) = build_file_writer(dir, settings.log.keep)?;
            base.with(
                tracing_subscriber::fmt::layer()
                    .with_writer(writer)
                    .with_ansi(false)
                    .compact(),
            )
            .init();
            std::panic::set_hook(wrapped_panic_hook());
            Ok(Some(guard))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct SharedBuffer(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedBuffer {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl SharedBuffer {
        fn contents(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).to_string()
        }
    }

    fn settings_with_path(path: Option<&Path>) -> Settings {
        Settings {
            llm: crate::settings::LlmSettings {
                url: "https://x.test".into(),
                model_id: "m".into(),
                key: None,
            },
            log: crate::settings::LogSettings {
                directive: "info".into(),
                path: path.map(Path::to_path_buf),
                keep: 14,
            },
            database: crate::settings::DatabaseSettings {
                url: "sqlite:///test/dev.db".into(),
            },
            server: crate::settings::ServerSettings {
                listen: crate::settings::DEFAULT_LISTEN.into(),
            },
            projects: crate::settings::ProjectsSettings { roots: vec![] },
        }
    }

    #[test]
    fn stderr_layer_renders_timestamp_level_target_message() {
        // 3.1 verify: local dispatcher, buffer writer — the full format
        // puts all four parts on the line.
        let buf = SharedBuffer::default();
        let dispatcher = Registry::default().with(EnvFilter::new("info")).with({
            let b = buf.clone();
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(move || b.clone())
        });
        tracing::subscriber::with_default(dispatcher, || {
            tracing::info!(target: "volhv::probe", "fielded {n}", n = 7);
        });
        let out = buf.contents();
        assert!(out.contains("INFO"), "{out}");
        assert!(out.contains("volhv::probe"), "{out}");
        assert!(out.contains("fielded 7"), "{out}");
        // Default timer: ISO-8601 UTC at line start, no feature gate.
        assert!(
            out.chars().next().is_some_and(char::is_numeric)
                && out.contains('T')
                && out.ends_with('\n'),
            "expected leading UTC timestamp in: {out}"
        );
    }

    #[test]
    fn fallback_arm_mutes_debug_keeps_warn() {
        // The production fallback arm of select_filter, exercised through
        // the same function production calls (review F3).
        let buf = SharedBuffer::default();
        let settings = settings_with_path(None);
        let dispatcher = Registry::default()
            .with(select_filter::<std::convert::Infallible>(
                // None: no usable RUST_LOG (unset, empty, or comma-only)
                None,
                &settings.log.directive,
            ))
            .with({
                let b = buf.clone();
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(move || b.clone())
            });
        tracing::subscriber::with_default(dispatcher, || {
            tracing::debug!("debug-chatter");
            tracing::warn!("warning-line");
        });
        let out = buf.contents();
        assert!(!out.contains("debug-chatter"), "{out}");
        assert!(out.contains("warning-line"), "{out}");
    }

    #[test]
    fn env_arm_overrides_configured_directive_wholesale() {
        // Precedence itself is load-tested here: a regression swapping the
        // arms of select_filter flips this (configured "warn" would mute
        // the env-governed debug event). Shell probe 5.1(d) is the
        // end-to-end twin; this is the repeatable one.
        let buf = SharedBuffer::default();
        let dispatcher = Registry::default()
            .with(select_filter::<std::convert::Infallible>(
                Some(Ok(EnvFilter::new("volhv=debug"))),
                "warn", // configured: would drop debug if it governed
            ))
            .with({
                let b = buf.clone();
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(move || b.clone())
            });
        tracing::subscriber::with_default(dispatcher, || {
            tracing::debug!(target: "volhv", "env-override-visible");
        });
        assert!(buf.contents().contains("env-override-visible"));
    }

    #[test]
    fn invalid_env_arm_falls_back_to_configured() {
        // The Err arm (RUST_LOG present, non-blank, invalid): fall back
        // to the configured directive, don't panic, don't go dark.
        let buf = SharedBuffer::default();
        let dispatcher = Registry::default()
            .with(select_filter(
                Some(Err::<EnvFilter, &str>("would-not-parse")),
                "warn",
            ))
            .with({
                let b = buf.clone();
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(move || b.clone())
            });
        tracing::subscriber::with_default(dispatcher, || {
            tracing::info!("info-under-warn");
            tracing::warn!("warn-under-warn");
        });
        let out = buf.contents();
        assert!(!out.contains("info-under-warn"), "{out}");
        assert!(out.contains("warn-under-warn"), "{out}");
    }

    #[test]
    fn blank_directives_are_recognized() {
        for blank in ["", "  ", ",", ",,", " , "] {
            assert!(all_segments_blank(blank), "{blank:?} must be blank");
        }
        for real in ["info", "info,", "volhv=debug,", " info "] {
            assert!(!all_segments_blank(real), "{real:?} must not be blank");
        }
    }

    #[test]
    fn present_but_blank_rust_log_counts_as_absent() {
        use std::ffi::OsStr;
        assert!(!should_use_env(None));
        for blank in ["", ",", " , "] {
            assert!(!should_use_env(Some(OsStr::new(blank))), "{blank:?}");
        }
        for real in ["info", "volhv=debug", "info,"] {
            assert!(should_use_env(Some(OsStr::new(real))), "{real:?}");
        }
    }

    #[test]
    fn canonical_directive_trims_and_drops_empty_segments() {
        assert_eq!(canonical_directive("info "), "info");
        assert_eq!(canonical_directive(" info "), "info");
        assert_eq!(
            canonical_directive("info , volhv=debug"),
            "info,volhv=debug"
        );
        assert_eq!(canonical_directive("info,,debug"), "info,debug");
        assert_eq!(canonical_directive("info,"), "info");
        assert_eq!(canonical_directive(" , "), "");
        // Round-7 F1: INTERIOR padding around `=` reaches the same
        // untrimmed slice (target "volhv " matches nothing, dark).
        assert_eq!(canonical_directive("volhv =debug"), "volhv=debug");
        assert_eq!(canonical_directive("volhv= debug"), "volhv=debug");
        assert_eq!(canonical_directive("volhv\t= debug "), "volhv=debug");
        // Bracketed segments (field/span syntax) may hold legitimate
        // whitespace inside quotes — untouched beyond edge trim.
        let bracketed = "svc[mod{file=\"a b\"}]=trace";
        assert_eq!(canonical_directive(bracketed), bracketed);
        // Round-8 F1: the text before `[` is a target token — padding
        // there parsed Ok into a dead "volhv " target (dark).
        assert_eq!(canonical_directive("volhv [x]=trace"), "volhv[x]=trace");
        assert_eq!(canonical_directive("volhv\t[x]=trace"), "volhv[x]=trace");
    }

    #[test]
    fn inter_token_whitespace_positions_are_exhaustive() {
        // Class-closure table (round-8 recommendation): every position
        // where whitespace can sit BETWEEN tokens is either normalized,
        // or fails the crate parse loudly, or is content. If a future
        // grammar/normalization change opens a new silent-Ok-dark slot,
        // this table is where to check first.
        use tracing_subscriber::filter::EnvFilter;
        // 1. Segment edges: normalized.
        assert_eq!(canonical_directive(" info "), "info");
        // 2. Both sides of `=`: normalized, valid.
        let eq = canonical_directive("volhv = debug");
        assert_eq!(eq, "volhv=debug");
        assert!(EnvFilter::try_new(&eq).is_ok());
        // 3. Before `[`: normalized, valid.
        let br = canonical_directive("volhv [server]=debug");
        assert_eq!(br, "volhv[server]=debug");
        assert!(EnvFilter::try_new(&br).is_ok());
        // 4. After `]`: cannot be normalized without touching bracketed
        //    content — and needs no normalization: FAILS the parse loudly.
        let after = canonical_directive("volhv[server] =debug");
        assert_eq!(after, "volhv[server] =debug");
        assert!(
            EnvFilter::try_new(&after).is_err(),
            "post-bracket padding must be a visible violation, never dark"
        );
        // 5. Inside brackets: content, preserved (quoted field value).
        let content = "svc[mod{file=\"a b\"}]=trace";
        assert_eq!(canonical_directive(content), content);
        assert!(EnvFilter::try_new(content).is_ok());
        // 6. Inside a token (e.g. "vol hv=debug"): Ok with target
        //    "vol hv" — matches nothing, as-written darkness like any
        //    nonexistent target. The parse is FAITHFUL here (no slice
        //    skew), so no normalization may rewrite token interiors;
        //    pinned Ok to mark the out-of-contract boundary — if a
        //    crate change ever flips this to Err, re-read this table.
        assert!(EnvFilter::try_new("vol hv=debug").is_ok());
        assert!(EnvFilter::try_new("volhv=verbose").is_err());
    }

    #[test]
    fn bracket_padded_env_override_governs_with_unpadded_meaning() {
        // Round-8 F1: "volhv [server]=debug" parsed Ok with target
        // "volhv " — dead prefix match, dark. Full entrance with the
        // worse-for-trust mixed form (info alive, tuning override
        // padded). Falsifiers: removing the `[`-prefix trim makes the
        // span-scoped debug invisible (dead target); env-arm removal
        // lets configured "warn" mute both.
        let buf = SharedBuffer::default();
        let dispatcher = Registry::default()
            .with(select_filter(
                build_env_override(Some(std::ffi::OsString::from(
                    " info , volhv [server]=debug ",
                ))),
                "warn",
            ))
            .with({
                let b = buf.clone();
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(move || b.clone())
            });
        tracing::subscriber::with_default(dispatcher, || {
            tracing::info!(target: "volhv", "bracket-info-visible");
            // Explicit span target: with a target on the directive
            // (`volhv[server]`), EnvFilter's span matching ALSO requires
            // the span's own target to start with it (directive.rs
            // cmp_metadata_target). The implicit target is module_path!(),
            // which was `volhv::…` while the crate was the `volhv` bin and
            // is `server::…` in the lib — the test must not ride the crate
            // name (block-store design D7 lib split).
            let span = tracing::info_span!(target: "volhv", "server");
            let _entered = span.enter();
            tracing::debug!(target: "volhv", "bracket-padding-visible");
        });
        assert!(buf.contents().contains("bracket-info-visible"));
        assert!(buf.contents().contains("bracket-padding-visible"));
    }

    #[test]
    fn interior_padded_env_override_governs_with_unpadded_meaning() {
        // Round-7 F1: "volhv =debug" validates in the crate (target
        // "volhv " + level debug) yet matches nothing. Full entrance
        // must normalize it. Falsifier: removing the split_once('=')
        // branch leaves the dark target filter; env-arm removal lets
        // configured "warn" mute the debug event.
        let buf = SharedBuffer::default();
        let dispatcher = Registry::default()
            .with(select_filter(
                build_env_override(Some(std::ffi::OsString::from(" volhv =debug "))),
                "warn",
            ))
            .with({
                let b = buf.clone();
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(move || b.clone())
            });
        tracing::subscriber::with_default(dispatcher, || {
            tracing::debug!(target: "volhv", "interior-padding-visible");
        });
        assert!(buf.contents().contains("interior-padding-visible"));
    }

    #[test]
    fn padded_env_override_governs_with_unpadded_meaning() {
        // Round-6 F1: the crate parses " info" as a nonsense target
        // filter (silently dark). Full env entrance — build_env_override
        // then select_filter, not a hand-built filter — must override
        // with the unpadded meaning. Falsifiers: dropping canonicalizing
        // yields the dark filter (assertion fails); dropping the env arm
        // lets configured "warn" mute the info event.
        let buf = SharedBuffer::default();
        let dispatcher = Registry::default()
            .with(select_filter(
                build_env_override(Some(std::ffi::OsString::from(" info "))),
                "warn", // configured: would mute the info witness
            ))
            .with({
                let b = buf.clone();
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(move || b.clone())
            });
        tracing::subscriber::with_default(dispatcher, || {
            tracing::info!(target: "volhv", "padded-env-visible");
        });
        assert!(buf.contents().contains("padded-env-visible"));
    }

    #[test]
    fn build_env_override_arms() {
        use std::ffi::OsString;
        assert!(build_env_override(None).is_none());
        assert!(build_env_override(Some(OsString::from(" , "))).is_none()); // blank = absent
        let invalid = build_env_override(Some(OsString::from("volhv=verbose")));
        assert!(matches!(invalid, Some(Err(()))), "invalid must fall back");
        // Non-UTF-8 must fall back, never panic.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let bogus = build_env_override(Some(OsString::from_vec(vec![0xFF, 0xFE])));
            assert!(matches!(bogus, Some(Err(()))));
        }
        assert!(matches!(
            build_env_override(Some(OsString::from(" info , volhv=debug "))),
            Some(Ok(_))
        ));
    }

    #[test]
    fn file_layer_lands_events_and_symlink() {
        // 3.2 verify: local dispatcher, real tempdir, guard dropped in-test.
        let dir = std::env::temp_dir().join(format!("volhv-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (writer, guard) = build_file_writer(&dir, 14).unwrap();
        let dispatcher = Registry::default().with(EnvFilter::new("info")).with(
            tracing_subscriber::fmt::layer()
                .with_writer(writer)
                .with_ansi(false)
                .compact(),
        );
        tracing::subscriber::with_default(dispatcher, || {
            tracing::info!(target: "volhv::probe", "file-probe-9k2");
        });
        drop(guard); // flush; the only flush guarantee the worker has
        let entries: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        let dated = entries
            .iter()
            .find(|n| n.starts_with("volhv.") && *n != "log.latest")
            .unwrap_or_else(|| panic!("no dated file in {entries:?}"));
        assert!(entries.contains(&"log.latest".to_string()), "{entries:?}");
        let content = std::fs::read_to_string(dir.join(dated)).unwrap();
        assert!(content.contains("file-probe-9k2"), "{content}");
        assert_eq!(
            std::fs::read_link(dir.join("log.latest"))
                .unwrap()
                .file_name(),
            Some(std::ffi::OsStr::new(dated))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    type HarnessHook = Box<dyn Fn(&std::panic::PanicHookInfo<'_>) + Send + Sync + 'static>;

    #[test]
    fn panic_hook_logs_event_and_delegates_to_previous() {
        // 3.3 verify: buffer-layer dispatcher on the panicking thread;
        // a sentinel hook installed beneath the wrap must observe running.
        // HAZARD NOTE (round-4): this swaps the PROCESS-GLOBAL panic hook.
        // The sentinel DELEGATES to the captured harness hook so panics on
        // other threads during the swap window still reach libtest's
        // reporting; future hook tests must keep that property or take
        // the hook under a module-wide Mutex.
        let buf = SharedBuffer::default();
        let sentinel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s_flag = sentinel.clone();
        let original: Arc<HarnessHook> = Arc::new(std::panic::take_hook());
        let h = Arc::clone(&original);
        std::panic::set_hook(Box::new(move |info| {
            s_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            h(info); // delegate: never swallow concurrent panics
        }));
        let wrapped = wrapped_panic_hook();
        std::panic::set_hook(wrapped);
        let dispatcher_buf = buf.clone();
        let r = std::panic::catch_unwind(move || {
            let dispatcher = Registry::default().with(EnvFilter::new("info")).with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(move || dispatcher_buf.clone()),
            );
            tracing::subscriber::with_default(dispatcher, || {
                panic!("LOGHOOK-panic-3v1");
            });
        });
        // Restore the harness hook: dropping the installed chain releases
        // its Arc clone, leaving exactly the reference we hold.
        let installed = std::panic::take_hook();
        drop(installed);
        match Arc::try_unwrap(original) {
            Ok(hook) => std::panic::set_hook(hook),
            // Unreachable (the only other reference died with `installed`),
            // but if hit, keep delegating rather than installing a silent hook.
            Err(arc) => std::panic::set_hook(Box::new(move |i| (*arc)(i))),
        }
        assert!(r.is_err(), "the panic must have happened");
        let out = buf.contents();
        assert!(out.contains("LOGHOOK-panic-3v1"), "{out}");
        assert!(out.contains("ERROR"), "{out}");
        assert!(
            sentinel.load(std::sync::atomic::Ordering::SeqCst),
            "previous hook must run"
        );
    }
}
