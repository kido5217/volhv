use serde::Deserialize;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// Compiled defaults — design D3 table. Not secrets (see design);
/// the operator's test endpoint and model, embedded so the binary
/// starts zero-config.
pub const DEFAULT_URL: &str = "https://ai.kido.ws/v1";
pub const DEFAULT_MODEL_ID: &str = "Qwen3.8-Flash-Next";

/// An API key. Plaintext is reachable only through `expose()`;
/// `Debug` is redacted and `Display`/`Serialize` are deliberately absent.
pub struct Secret(String);

impl Secret {
    pub(crate) fn new(value: String) -> Self {
        Self(value)
    }

    /// The only plaintext accessor. Call sites: the (future) LLM client.
    #[allow(dead_code)] // consumed by the first provider call (next change)
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([REDACTED])")
    }
}

#[derive(Debug)]
pub struct LlmSettings {
    pub url: String,
    pub model_id: String,
    pub key: Option<Secret>,
}

/// Compiled defaults for `[log]` — server-logging design D4/D3.
pub const DEFAULT_LOG_DIRECTIVE: &str = "info";
pub const DEFAULT_LOG_KEEP: usize = 14;

#[derive(Debug)]
pub struct LogSettings {
    pub directive: String,
    pub path: Option<PathBuf>,
    pub keep: usize,
}

impl Default for LogSettings {
    fn default() -> Self {
        Self {
            directive: DEFAULT_LOG_DIRECTIVE.to_string(),
            path: None,
            keep: DEFAULT_LOG_KEEP,
        }
    }
}

#[derive(Debug)]
pub struct Settings {
    pub llm: LlmSettings,
    pub log: LogSettings,
}

/// All violations found in one resolution pass. Messages are synthesized
/// by this module; the only library Displays ever embedded are plain OS
/// io errors (e.g. `create_dir_all`'s), which cannot carry configured
/// values or file contents. Library parse errors are never embedded —
/// they quote source — so no message can echo configured secret values
/// (spec req 4).
#[derive(Debug)]
pub struct SettingsError {
    pub violations: Vec<String>,
}

impl SettingsError {
    fn one(violation: String) -> Self {
        Self {
            violations: vec![violation],
        }
    }
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "settings error:")?;
        for v in &self.violations {
            write!(f, "\n  - {v}")?;
        }
        Ok(())
    }
}

impl std::error::Error for SettingsError {}

/// CLI's only role: selecting the config file. No setting values travel here.
#[derive(Debug)]
pub enum FileSelection {
    /// `volhv.toml` in the working directory if present; defaults otherwise.
    Default,
    /// Explicit `--config` path; absence is an error.
    Explicit(PathBuf),
}

pub fn resolve(selection: FileSelection) -> Result<Settings, SettingsError> {
    let cwd = std::env::current_dir()
        .map_err(|e| SettingsError::one(format!("cannot read working directory: {e}")))?;
    resolve_at(&cwd, selection)
}

pub(crate) fn resolve_at(cwd: &Path, selection: FileSelection) -> Result<Settings, SettingsError> {
    let path = match &selection {
        FileSelection::Default => {
            let p = cwd.join("volhv.toml");
            p.exists().then_some(p)
        }
        FileSelection::Explicit(p) => {
            let abs = if p.is_absolute() {
                p.clone()
            } else {
                cwd.join(p)
            };
            if !abs.exists() {
                return Err(SettingsError::one(format!(
                    "config file not found: {}",
                    abs.display()
                )));
            }
            Some(abs)
        }
    };

    let raw = match &path {
        None => RawFile::default(),
        Some(p) => read_file(p)?,
    };

    let display = path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<defaults>".to_string());

    let mut violations: Vec<String> = Vec::new();

    // Unknown keys, named. Sorted for stable output.
    let mut unknown: Vec<String> = raw
        .rest
        .keys()
        .map(|k| format!("unrecognized settings key: {k}"))
        .collect();
    unknown.extend(
        raw.llm
            .as_ref()
            .map(|l| {
                l.rest
                    .keys()
                    .map(|k| format!("unrecognized settings key: llm.{k}"))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
    );
    unknown.extend(
        raw.log
            .as_ref()
            .map(|l| {
                l.rest
                    .keys()
                    .map(|k| format!("unrecognized settings key: log.{k}"))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
    );
    unknown.sort();
    violations.append(&mut unknown);

    let llm = raw.llm.unwrap_or_default();

    let url = match llm.url.as_ref().map(value_as_string) {
        Some(Err(_)) => {
            violations.push(format!("{display}: llm.url: expected a string"));
            DEFAULT_URL.to_string()
        }
        Some(Ok(s)) => match normalized_http_url(&s) {
            Some(normalized) => normalized,
            None => {
                violations.push(format!(
                    "{display}: llm.url: expected an absolute http(s) URL"
                ));
                DEFAULT_URL.to_string()
            }
        },
        None => DEFAULT_URL.to_string(),
    };

    let model_id = match llm.model_id.as_ref().map(value_as_string) {
        Some(Err(_)) => {
            violations.push(format!("{display}: llm.model_id: expected a string"));
            DEFAULT_MODEL_ID.to_string()
        }
        Some(Ok(s)) => s,
        None => DEFAULT_MODEL_ID.to_string(),
    };

    // Empty or absent => absent; only a non-empty string creates a Secret.
    let key = match llm.key.as_ref().map(value_as_string) {
        Some(Err(_)) => {
            violations.push(format!("{display}: llm.key: expected a string"));
            None
        }
        Some(Ok(s)) => (!s.is_empty()).then(|| Secret::new(s)),
        None => None,
    };

    let rawlog = raw.log.unwrap_or_default();

    let directive = match rawlog.directive.as_ref().map(value_as_string) {
        Some(Err(_)) => {
            violations.push(format!("{display}: log.directive: expected a string"));
            DEFAULT_LOG_DIRECTIVE.to_string()
        }
        Some(Ok(s)) => {
            // Normalize first (design D3): padded segments would pass the
            // blank rule yet slice into a nonsense target directive in the
            // crate's parser — silently dark. Store and validate the ONE
            // canonical string, so validated == constructed at init.
            let s = crate::logging::canonical_directive(&s);
            // Multi-directive form required; construction at init cannot
            // fail for this value. After canonicalization a blank input is
            // exactly `""` — which `try_new` parses into a valid
            // accept-nothing filter, so it must be rejected separately:
            // "left blank" must not mean "go dark" — same rule the env
            // hatch applies to RUST_LOG (whitespace-only raw forms would
            // fail the parse instead; caught here before it).
            if crate::logging::all_segments_blank(&s) {
                violations.push(format!("{display}: log.directive: must not be empty"));
            } else if tracing_subscriber::filter::EnvFilter::try_new(&s).is_err() {
                violations.push(format!(
                    "{display}: log.directive: not a valid level filter directive \
                     (expected e.g. \"info,volhv=debug\")"
                ));
            }
            s
        }
        None => DEFAULT_LOG_DIRECTIVE.to_string(),
    };

    let keep = match rawlog.keep.as_ref() {
        None => DEFAULT_LOG_KEEP,
        Some(v) => match v.as_integer() {
            None => {
                violations.push(format!("{display}: log.keep: expected an integer"));
                DEFAULT_LOG_KEEP
            }
            Some(n) if n < 1 => {
                violations.push(format!("{display}: log.keep: must be at least 1"));
                DEFAULT_LOG_KEEP
            }
            // try_from, not `as`: on a 32-bit target a too-large value
            // must fail loudly, not truncate silently.
            Some(n) => match usize::try_from(n) {
                Ok(k) => k,
                Err(_) => {
                    violations.push(format!("{display}: log.keep: out of range"));
                    DEFAULT_LOG_KEEP
                }
            },
        },
    };

    // Directory created here (design D4): path problems join the fail-fast
    // violation batch instead of surfacing mid-run. Residual I/O at init is
    // the subscriber-construction path, reported via stderr, never a panic.
    let path = match rawlog.path.as_ref().map(value_as_string) {
        Some(Err(_)) => {
            violations.push(format!("{display}: log.path: expected a string"));
            None
        }
        Some(Ok(s)) => {
            let p = if Path::new(&s).is_absolute() {
                PathBuf::from(&s)
            } else {
                cwd.join(&s)
            };
            match std::fs::create_dir_all(&p).and_then(|()| write_probe(&p)) {
                Ok(()) => Some(p),
                Err(e) => {
                    violations.push(format!(
                        "{display}: log.path: cannot create or write log directory: {e}"
                    ));
                    None
                }
            }
        }
        None => None,
    };

    if !violations.is_empty() {
        return Err(SettingsError { violations });
    }

    Ok(Settings {
        llm: LlmSettings { url, model_id, key },
        log: LogSettings {
            directive,
            path,
            keep,
        },
    })
}

fn value_as_string(v: &toml::Value) -> Result<String, ()> {
    v.as_str().map(str::to_string).ok_or(())
}

/// create_dir_all returns Ok for an EXISTING directory without checking
/// anything about it (review F2): the write probe makes "cannot be used
/// as a directory" (settings delta) true at validation, batched with the
/// rest, instead of surfacing at init with a path- but not key-named
/// error.
/// Design notes (review rounds 2–3):
/// - Sentinel name is PID+thread-unique: no concurrent probe — thread
///   or process — can occupy the name our create needs, so no
///   create-side collision with honest peers (a shared name livelocks
///   symmetric concurrent resolvers — the round-3 race test proved it).
/// - `create_new` (O_EXCL) never FOLLOWS a symlink: a planted sentinel
///   name is unlinked and replaced, never truncated through. The unlink
///   retry stays bounded for the persistent-adversary case.
/// - The successful create is the proof; cleanup only sweeps. A peer
///   may unlink our file mid-flight — benign (NotFound swallowed).
/// - Stale `.volhv-write-probe*` leftovers (killed runs) are swept best
///   effort; none of them ever matches the appender's `volhv.`
///   retention prefix.
fn write_probe(dir: &Path) -> std::io::Result<()> {
    use std::fs::OpenOptions;
    let tid = format!("{:?}", std::thread::current().id());
    let sentinel = dir.join(format!(
        ".volhv-write-probe-{}-{}",
        std::process::id(),
        tid.chars().filter(char::is_ascii_digit).collect::<String>()
    ));
    let exclusive = || {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&sentinel)
    };
    let mut last_err = None;
    for _ in 0..16 {
        match exclusive() {
            Ok(f) => {
                drop(f);
                swallow_not_found(std::fs::remove_file(&sentinel))?;
                sweep_stale_probes(dir);
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Only an adversary (or a recycled PID+TID collision)
                // can occupy our unique name: unlink and retry.
                swallow_not_found(std::fs::remove_file(&sentinel))?;
                last_err = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.expect("loop ran at least once on AlreadyExists"))
}

fn sweep_stale_probes(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(".volhv-write-probe")
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Cleanup is not the proof — the successful exclusive create is. Two
/// concurrent resolves can cross unlink paths on the shared sentinel
/// name; a missing file at cleanup is benign, not a writability failure
/// (review round 3 F3). Persistent foreign entries still fail the probe
/// through the retry loop's final error.
fn swallow_not_found(r: std::io::Result<()>) -> std::io::Result<()> {
    match r {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Spec req: absolute http(s) URL; empty fails; no userinfo; no
/// whitespace or control characters, raw or escaped (settings-url-hardening:
/// WHATWG parsing silently trims/strips them, which can change the host —
/// gating before parsing keeps checked == stored).
fn normalized_http_url(s: &str) -> Option<String> {
    if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let u = url::Url::parse(s).ok()?;
    if !u.username().is_empty() || u.password().is_some() {
        return None;
    }
    (matches!(u.scheme(), "http" | "https") && !u.host_str().unwrap_or_default().is_empty())
        .then(|| u.as_str().to_owned())
}

/// File shape: typed fields are raw `toml::Value`s so a wrong type is
/// reported by us (sanitized) instead of by serde (which quotes the
/// offending value). Unknown keys are collected, not denied, for the
/// same reason — aggregation over first-error, naming over echoing.
/// Deliberately NOT `Debug`: these structs hold the key in plaintext
/// between read and `Settings` construction (design D2: redaction must
/// survive `{:?}` anywhere).
#[derive(Default, Deserialize)]
#[serde(default)]
struct RawFile {
    llm: Option<RawLlm>,
    log: Option<RawLog>,
    #[serde(flatten)]
    rest: HashMap<String, toml::Value>,
}

/// Deliberately NOT `Debug` (same reason as `RawLlm`).
#[derive(Default, Deserialize)]
#[serde(default)]
struct RawLog {
    directive: Option<toml::Value>,
    path: Option<toml::Value>,
    keep: Option<toml::Value>,
    #[serde(flatten)]
    rest: HashMap<String, toml::Value>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawLlm {
    url: Option<toml::Value>,
    model_id: Option<toml::Value>,
    key: Option<toml::Value>,
    #[serde(flatten)]
    rest: HashMap<String, toml::Value>,
}

fn read_file(p: &Path) -> Result<RawFile, SettingsError> {
    let display = p.display().to_string();
    let text = std::fs::read_to_string(p)
        .map_err(|e| SettingsError::one(format!("{display}: cannot read config file: {e}")))?;

    // Syntax first, as plain Value — success here proves the shape pass
    // failure below can only be structural, never syntactic.
    // (toml 1.x: from_str parses a document; FromStr<Value> is inline-only.)
    if let Err(e) = toml::from_str::<toml::Value>(&text) {
        return Err(SettingsError::one(format!(
            "{display}: invalid TOML ({})",
            position(&text, e.span())
        )));
    }
    toml::from_str::<RawFile>(&text).map_err(|e| {
        SettingsError::one(format!(
            "{display}: settings have the wrong shape ({}, expected tables of values)",
            position(&text, e.span())
        ))
    })
}

/// Line/column of a span, computed locally. Deliberately position-only:
/// toml's error Display and message() echo source content, and a config
/// parse failure must not print configured values (spec req 4).
/// Char-boundary-safe (a mid-char slice panics, and the std panic
/// message prints the sliced string — the exact leak this fn prevents)
/// and reports character columns, not byte offsets.
fn position(text: &str, span: Option<std::ops::Range<usize>>) -> String {
    let Some(span) = span else {
        return "position unavailable".to_string();
    };
    let start = span.start.min(text.len());
    let start = (0..=start)
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0);
    let before = &text[..start];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let col = before[line_start..].chars().count() + 1;
    format!("line {line}, column {col}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("volhv-settings-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn with_config(name: &str, contents: &str) -> PathBuf {
        let dir = fixture_dir(name);
        std::fs::write(dir.join("volhv.toml"), contents).unwrap();
        dir
    }

    /// The chmod-000 and /proc probes below assume non-root (root
    /// bypasses mode bits). Detected via /proc/self/status (no libc);
    /// the flake's dev shell never runs as root.
    fn running_as_root() -> bool {
        std::fs::read_to_string("/proc/self/status")
            .map(|s| {
                s.lines()
                    .find_map(|l| l.trim_start().strip_prefix("Uid:"))
                    .and_then(|rest| rest.split_whitespace().next())
                    .is_some_and(|uid| uid == "0")
            })
            .unwrap_or(false)
    }

    #[test]
    fn secret_debug_is_redacted() {
        let s = Secret::new("SENTINEL-A-value".into());
        assert_eq!(format!("{s:?}"), "Secret([REDACTED])");
    }

    #[test]
    fn settings_debug_never_shows_key() {
        let settings = Settings {
            llm: LlmSettings {
                url: "https://x.test".into(),
                model_id: "m".into(),
                key: Some(Secret::new("SENTINEL-B-value".into())),
            },
            log: LogSettings::default(),
        };
        let dbg = format!("{settings:?}");
        assert!(!dbg.contains("SENTINEL-B-value"));
        assert!(dbg.contains("[REDACTED]"));
    }

    #[test]
    fn no_default_file_resolves_to_compiled_defaults() {
        let dir = fixture_dir("nofile");
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert_eq!(s.llm.url, DEFAULT_URL);
        assert_eq!(s.llm.model_id, DEFAULT_MODEL_ID);
        assert!(s.llm.key.is_none());
    }

    #[test]
    fn file_overrides_defaults() {
        let dir = with_config(
            "override",
            "[llm]\nurl = \"https://file.test/v1\"\nmodel_id = \"file-model\"\n",
        );
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert_eq!(s.llm.url, "https://file.test/v1");
        assert_eq!(s.llm.model_id, "file-model");
    }

    #[test]
    fn missing_explicit_file_names_the_path() {
        let dir = fixture_dir("missing-explicit");
        let e = resolve_at(&dir, FileSelection::Explicit("nope-here.toml".into())).unwrap_err();
        assert!(e.violations[0].contains("nope-here.toml"));
    }

    #[test]
    fn unparseable_file_names_path_and_position_without_echoing() {
        // The sentinel sits ON the offending line: a Display-based
        // message would echo it. Ours is position-only.
        let dir = with_config("unparseable", "llm.key = SENTINEL-P [[[\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("volhv.toml"), "{msg}");
        assert!(msg.contains("invalid TOML"), "{msg}");
        assert!(msg.contains("line 1"), "{msg}");
        assert!(!msg.contains("SENTINEL-P"), "{msg}");
    }

    #[test]
    fn all_violations_are_listed_at_once() {
        let dir = with_config(
            "aggregate",
            "top_level_junk = 1\n[llm]\nurl = \"not a url\"\nmodle_id = \"x\"\nkey = \"SENTINEL-U\"\n",
        );
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("llm.url"), "{msg}");
        assert!(msg.contains("modle_id"), "{msg}");
        assert!(msg.contains("top_level_junk"), "{msg}");
        assert!(!msg.contains("SENTINEL-U"), "{msg}");
        assert_eq!(e.violations.len(), 3);
    }

    #[test]
    fn wrong_typed_values_fail_without_echoing() {
        let dir = with_config("types", "[llm]\nkey = 4242\nmodel_id = [1]\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("llm.key: expected a string"), "{msg}");
        assert!(msg.contains("llm.model_id: expected a string"), "{msg}");
        assert!(!msg.contains("4242"), "{msg}");
    }

    #[test]
    fn empty_key_is_absent() {
        let dir = with_config("emptykey", "[llm]\nkey = \"\"\n");
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert!(s.llm.key.is_none());
    }

    #[test]
    fn url_with_whitespace_or_control_chars_fails() {
        // Silent trimming/stripping is gone (settings-url-hardening):
        // padding, embedded tabs, and escaped control chars all fail.
        for bad in [
            " https://x.test/v1 ",
            "https://a\\tb.test",
            "https://a.test\\n@evil.test/x",
        ] {
            let dir = with_config(
                &format!("ws-{}", bad.len()),
                &format!("[llm]\nurl = \"{bad}\"\n"),
            );
            let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
            assert!(e.to_string().contains("llm.url"), "{bad:?}: {e}");
            assert!(!e.to_string().contains("evil.test"), "{bad:?}: {e}");
        }
    }

    #[test]
    fn url_with_credentials_fails_without_echoing_them() {
        let dir = with_config(
            "userinfo",
            "[llm]\nurl = \"https://user:SENTINEL-UI@x.test\"\n",
        );
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("llm.url"), "{msg}");
        assert!(!msg.contains("SENTINEL-UI"), "{msg}");
    }

    #[test]
    fn plain_url_stores_unchanged() {
        let dir = with_config("plainurl", "[llm]\nurl = \"https://x.test/v1\"\n");
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert_eq!(s.llm.url, "https://x.test/v1");
    }

    #[test]
    fn position_columns_count_characters_not_bytes() {
        // Cyrillic key: the bad token sits at char column 14, byte 22.
        let dir = with_config("utf8col", "[llm]\n\"ключключ\" = zzz\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("line 2, column 14"), "{msg}");
        assert!(!msg.contains("column 22"), "{msg}");
    }

    #[test]
    fn empty_or_non_http_urls_fail() {
        for bad in ["", "not a url", "mailto:bot@x", "ftp://x.test"] {
            let dir = with_config(
                &format!("url-{bad:?}"),
                &format!("[llm]\nurl = \"{bad}\"\n"),
            );
            let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
            assert!(e.to_string().contains("llm.url"), "{bad:?}: {e}");
        }
    }

    #[test]
    fn log_section_defaults_when_absent() {
        let dir = fixture_dir("log-absent");
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert_eq!(s.log.directive, "info");
        assert_eq!(s.log.keep, 14);
        assert_eq!(s.log.path, None, "file sink off by default");
    }

    #[test]
    fn log_section_values_pass_through() {
        let dir = fixture_dir("log-pass");
        let logs = dir.join("mylogs");
        let cfg = format!(
            "[log]\ndirective = \"warn,volhv=trace\"\nkeep = 5\npath = \"{}\"\n",
            logs.display()
        );
        std::fs::write(dir.join("volhv.toml"), cfg).unwrap();
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert_eq!(s.log.directive, "warn,volhv=trace");
        assert_eq!(s.log.keep, 5);
        assert_eq!(s.log.path, Some(logs), "directory created at resolution");
    }

    #[test]
    fn relative_log_path_anchors_at_cwd() {
        let dir = with_config("log-rel", "[log]\npath = \"logs\"\n");
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert_eq!(s.log.path, Some(dir.join("logs")));
    }

    #[test]
    fn unknown_key_in_log_names_the_dotted_path() {
        // The MODIFIED settings scenario: nested-section unknown keys are
        // named by their dotted path, value never echoed.
        let dir = with_config("log-typo", "[log]\nkepp = \"SENTINEL-K\"\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("unrecognized settings key: log.kepp"), "{msg}");
        assert!(!msg.contains("SENTINEL-K"), "{msg}");
    }

    #[test]
    fn invalid_directive_names_key_never_the_value() {
        let dir = with_config("log-baddir", "[log]\ndirective = \"volhv=verbose\"\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("log.directive"), "{msg}");
        assert!(!msg.contains("verbose"), "{msg}");
    }

    #[test]
    fn multi_directive_form_accepted() {
        let dir = with_config(
            "log-multidir",
            "[log]\ndirective = \"volhv=debug,tower_http=debug\"\n",
        );
        assert!(resolve_at(&dir, FileSelection::Default).is_ok());
    }

    #[test]
    fn padded_directive_resolves_to_canonical_form() {
        // Round-6 F1: a padded segment must never reach the filter as a
        // silent accept-nothing target. The stored value IS the canonical
        // string (validated == constructed).
        let dir = with_config(
            "log-padded",
            "[log]\ndirective = \" info , volhv=debug \"\n",
        );
        let s = resolve_at(&dir, FileSelection::Default).expect("padded is valid");
        assert_eq!(s.log.directive, "info,volhv=debug");
        let dir = with_config("log-padded-single", "[log]\ndirective = \"info \"\n");
        let s = resolve_at(&dir, FileSelection::Default).expect("padded is valid");
        assert_eq!(s.log.directive, "info");
        // Round-7 F1: interior padding around `=` normalizes too.
        let dir = with_config("log-padded-eq", "[log]\ndirective = \"volhv =debug\"\n");
        let s = resolve_at(&dir, FileSelection::Default).expect("padded is valid");
        assert_eq!(s.log.directive, "volhv=debug");
        // Round-8 F1 bracket form asserted at the settings entrance
        // (tasks 2.2), not only in the logging-side table.
        let dir = with_config(
            "log-padded-br",
            "[log]\ndirective = \"volhv [server]=debug\"\n",
        );
        let s = resolve_at(&dir, FileSelection::Default).expect("padded is valid");
        assert_eq!(s.log.directive, "volhv[server]=debug");
    }

    #[test]
    fn keep_below_one_or_wrong_type_fails() {
        for bad in ["0", "-3", "\"many\""] {
            let dir = with_config(
                &format!("log-keep-{bad}"),
                &format!("[log]\nkeep = {bad}\n"),
            );
            let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
            assert!(e.to_string().contains("log.keep"), "{bad}: {e}");
        }
    }

    #[test]
    fn unusable_log_paths_are_named_violations() {
        if running_as_root() {
            eprintln!("skipping as root: /proc may permit mkdir for uid 0");
            return;
        }
        // existing regular file, and a path that cannot be created.
        let dir = fixture_dir("log-path");
        std::fs::write(dir.join("afile"), "").unwrap();
        for bad in [dir.join("afile"), PathBuf::from("/proc/volhv-nope/logs")] {
            let dir2 = fixture_dir(&format!(
                "log-path-{}",
                bad.file_name().unwrap().to_string_lossy()
            ));
            std::fs::write(
                dir2.join("volhv.toml"),
                format!("[log]\npath = \"{}\"\n", bad.display()),
            )
            .unwrap();
            let e = resolve_at(&dir2, FileSelection::Default).unwrap_err();
            assert!(e.to_string().contains("log.path"), "{bad:?}: {e}");
        }
    }

    #[test]
    fn log_violations_batch_with_the_rest() {
        if running_as_root() {
            eprintln!("skipping as root: /proc/x may be creatable for uid 0");
            return;
        }
        let dir = with_config(
            "log-batch",
            "[llm]\nurl = \"nope\"\n[log]\ndirective = \"volhv=verbose\"\nkeep = 0\npath = \"/proc/x/y\"\n",
        );
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        for key in ["llm.url", "log.directive", "log.keep", "log.path"] {
            assert!(msg.contains(key), "{key} missing from: {msg}");
        }
        assert_eq!(e.violations.len(), 4);
    }

    #[test]
    fn empty_or_whitespace_directive_fails() {
        // EnvFilter::try_new("") is Ok(accept-nothing) — "left blank"
        // must not mean "go dark" (review F1).
        for blank in ["", "   ", ",", " , "] {
            let dir = with_config(
                &format!("dir-blank-{:?}", blank),
                &format!("[log]\ndirective = \"{blank}\"\n"),
            );
            let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
            let msg = e.to_string();
            assert!(msg.contains("log.directive"), "{blank:?}: {msg}");
            assert!(msg.contains("must not be empty"), "{blank:?}: {msg}");
        }
    }

    #[test]
    fn unwritable_existing_log_dir_named_at_validation() {
        if running_as_root() {
            eprintln!("skipping as root: mode 000 is not enforced for uid 0");
            return;
        }
        // create_dir_all says Ok for any existing dir (review F2); the
        // write probe must catch this at resolution, in the batch.
        let dir = fixture_dir("log-unwritable");
        let logs = dir.join("locked");
        std::fs::create_dir(&logs).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::write(
            dir.join("volhv.toml"),
            format!("[log]\npath = \"{}\"\n", logs.display()),
        )
        .unwrap();
        let outcome = resolve_at(&dir, FileSelection::Default);
        // Cleanup before asserting: a failing assert must not leave a
        // locked directory behind (review round-2 test hygiene).
        std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o755)).unwrap();
        let e = outcome.unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("log.path"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_probe_survives_leftovers_and_concurrent_resolves() {
        // Round-3 F3: cleanup races between concurrent resolves must not
        // produce spurious violations; a leftover from a killed run must
        // be absorbed. Before the NotFound-swallowing fix this test could
        // intermittently fail.
        let dir = fixture_dir("probe-race");
        std::fs::create_dir_all(&dir).unwrap();
        // Stale leftover from a run killed mid-probe (old fixed name and
        // a fake-foreign pid name): the sweep must clear both.
        std::fs::write(dir.join(".volhv-write-probe"), b"x").unwrap();
        std::fs::write(dir.join(".volhv-write-probe-999998"), b"x").unwrap();
        write_probe(&dir).unwrap();
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".volhv-write-probe")
            })
            .collect();
        assert!(leftovers.is_empty(), "sweep missed: {leftovers:?}");
        let hammer = |d: PathBuf| {
            std::thread::spawn(move || (0..50).map(|_| write_probe(&d)).collect::<Vec<_>>())
        };
        let a = hammer(dir.clone());
        let b = hammer(dir.clone());
        for r in a.join().unwrap().into_iter().chain(b.join().unwrap()) {
            assert!(r.is_ok(), "{r:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_probe_does_not_follow_planted_symlink() {
        // Round-2 F1: the sentinel is opened with create_new (O_EXCL
        // never follows links); the recovery path must UNLINK a planted
        // link, not truncate its target. Plant at the exact name this
        // thread's probe will use, plus a stale fixed-name leftover.
        let dir = fixture_dir("probe-symlink");
        let logs = dir.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, "keep me").unwrap();
        let tid = format!("{:?}", std::thread::current().id());
        let mine = format!(
            ".volhv-write-probe-{}-{}",
            std::process::id(),
            tid.chars().filter(char::is_ascii_digit).collect::<String>()
        );
        std::os::unix::fs::symlink(&victim, logs.join(&mine)).unwrap();
        std::os::unix::fs::symlink(&victim, logs.join(".volhv-write-probe-999997")).unwrap();
        std::fs::write(
            dir.join("volhv.toml"),
            format!("[log]\npath = \"{}\"\n", logs.display()),
        )
        .unwrap();
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert_eq!(s.log.path, Some(logs.clone()));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");
        assert!(!logs.join(&mine).exists(), "sentinel must be cleaned up");
        assert!(
            !logs.join(".volhv-write-probe-999997").exists(),
            "sweep must clear stale probe names too"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn example_config_resolves() {
        // Task 4.2: the committed example must stay parseable — including
        // its empty-but-present [log] section (all keys commented).
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("volhv.example.toml");
        let s = resolve_at(Path::new("/"), FileSelection::Explicit(repo)).unwrap();
        assert_eq!(s.llm.url, DEFAULT_URL);
        assert_eq!(s.log.directive, DEFAULT_LOG_DIRECTIVE);
        assert_eq!(s.log.keep, DEFAULT_LOG_KEEP);
        assert!(s.llm.key.is_some(), "placeholder key present");
    }
}
