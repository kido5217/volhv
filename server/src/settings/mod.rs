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

    /// The only plaintext accessor. Call sites: the HTTP turn provider
    /// (llm-turn) — request construction only, never logs or provenance.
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

/// Compiled default for `[database]` — server-block-store design D5. The
/// location itself is relative; resolution absolutizes it against the
/// resolve-time cwd (the `log.path` rule, `.` components dropped).
pub const DEFAULT_DB_URL: &str = "sqlite://./dev.db";

/// No `Default` impl: a bare struct literal would carry the UN-absolutized
/// compiled default and look like a resolved value.
#[derive(Debug)]
pub struct DatabaseSettings {
    pub url: String,
}

/// Compiled default for `[server]` — walking-skeleton spec (settings delta).
/// Loopback on purpose: the server never exposes itself publicly unless the
/// operator says so.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:8765";

/// No `Default` impl (same discipline as `DatabaseSettings`): construction
/// goes through `resolve()` so the value is always the validated one.
#[derive(Debug)]
pub struct ServerSettings {
    pub listen: String,
}

/// Compiled default for `[projects]` — sessions change D1/D3: an EMPTY
/// root list means no project path is authorizable (project creation
/// refuses; sessions stay usable). Roots are absolute paths declaring
/// where project folders may live; existence is deliberately NOT
/// required at resolution — the anchor is consumed by a future fs plane.
///
/// No `Default` impl (same discipline as `ServerSettings`): construction
/// goes through `resolve()` so the value is always the validated one.
#[derive(Debug)]
pub struct ProjectsSettings {
    pub roots: Vec<PathBuf>,
}

#[derive(Debug)]
pub struct Settings {
    pub llm: LlmSettings,
    pub log: LogSettings,
    pub database: DatabaseSettings,
    pub server: ServerSettings,
    pub projects: ProjectsSettings,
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
    unknown.extend(
        raw.database
            .as_ref()
            .map(|d| {
                d.rest
                    .keys()
                    .map(|k| format!("unrecognized settings key: database.{k}"))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
    );
    unknown.extend(
        raw.server
            .as_ref()
            .map(|s| {
                s.rest
                    .keys()
                    .map(|k| format!("unrecognized settings key: server.{k}"))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
    );
    unknown.extend(
        raw.projects
            .as_ref()
            .map(|p| {
                p.rest
                    .keys()
                    .map(|k| format!("unrecognized settings key: projects.{k}"))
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

    // Empty, whitespace-only, or absent => absent; only a real string
    // creates a Secret. Surrounding whitespace is trimmed: a pasted
    // key's padding is a typo, not part of the secret, and untrimmed
    // "   " would pass the key gate and 401 every turn silently. (The
    // url grammar fails loudly on whitespace instead — there padding
    // signals a corrupted identifier, while a key is opaque.)
    let key = match llm.key.as_ref().map(value_as_string) {
        Some(Err(_)) => {
            violations.push(format!("{display}: llm.key: expected a string"));
            None
        }
        Some(Ok(s)) => {
            let s = s.trim().to_string();
            (!s.is_empty()).then(|| Secret::new(s))
        }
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

    // [database] — server-block-store design D5. Hand-rolled `sqlite://` rule:
    // it rejects every character sqlx 0.9.1's parser reinterprets (`?` query
    // split, `%` percent-decode, `#` fragment, exact `:memory:` special case;
    // sqlx-sqlite options/parse.rs), so an accepted value reaches
    // SqliteConnectOptions::from_str unchanged — the spec's literal-path
    // promise holds at the open boundary. Interior whitespace stays legal
    // (no WHATWG host-relocation hazard here).
    let rawdb = raw.database.unwrap_or_default();
    let database_part_default = DEFAULT_DB_URL
        .strip_prefix("sqlite://")
        .expect("compiled default carries its prefix");

    // At most one violation per resolution for this key: the probe runs only
    // when the shape and absolutization passed. The violation arms' placeholder
    // url is never consumed — the non-empty batch returns Err below.
    let database_url = match rawdb.url.as_ref().map(value_as_string) {
        Some(Err(_)) => {
            violations.push(format!("{display}: database.url: expected a string"));
            String::new()
        }
        Some(Ok(s)) => match database_url_shape(&s).and_then(|part| absolutize(cwd, part)) {
            Ok((url, abs)) => {
                // Usability probe for file-supplied values only (spec): the
                // same create-and-write-probe rule as log.path, on the
                // parent of the resolved file location.
                let dir = abs.parent().unwrap_or(&abs);
                match std::fs::create_dir_all(dir).and_then(|()| write_probe(dir)) {
                    Ok(()) => url,
                    Err(e) => {
                        violations.push(format!(
                            "{display}: database.url: cannot create or write database directory: {e}"
                        ));
                        String::new()
                    }
                }
            }
            Err(why) => {
                violations.push(format!("{display}: database.url: {why}"));
                String::new()
            }
        },
        // The compiled default is absolutized like a supplied value but
        // never probed (design D5): a read-only cwd must not break
        // `settings show` on a store nothing opens yet. The post-absolutize
        // denylist still applies: the cwd itself can introduce a rejected
        // character.
        None => match absolutize(cwd, database_part_default) {
            Ok((url, _)) => url,
            Err(why) => {
                violations.push(format!("{display}: database.url: {why}"));
                String::new()
            }
        },
    };

    // [server] — walking-skeleton settings delta. Hand-rolled host:port rule
    // (NOT SocketAddr parse): the spec's "host-port pair" admits named hosts
    // (`localhost:9000`), which SocketAddr would reject. The rule is purely
    // syntactic and echo-free: DNS resolution of a named host is bind-time
    // work (group 6), the resolution-time contract is the shape.
    let rawsrv = raw.server.unwrap_or_default();
    let listen = match rawsrv.listen.as_ref().map(value_as_string) {
        Some(Err(_)) => {
            violations.push(format!("{display}: server.listen: expected a string"));
            DEFAULT_LISTEN.to_string()
        }
        Some(Ok(s)) => {
            if s.trim().is_empty() {
                violations.push(format!("{display}: server.listen: must not be empty"));
            } else if let Some(why) = listen_shape(&s) {
                violations.push(format!("{display}: server.listen: {why}"));
            }
            s
        }
        None => DEFAULT_LISTEN.to_string(),
    };

    // [projects] — sessions change. `roots` is a list of absolute paths;
    // an absent section, absent key, or empty list resolves to empty
    // (startable, nothing authorizable). Messages name the dotted key
    // and the offending index and never echo the value — the settings
    // error channel must not print operator paths (spec req 4 posture).
    let rawproj = raw.projects.unwrap_or_default();
    let roots: Vec<PathBuf> = match rawproj.roots.as_ref() {
        None => Vec::new(),
        Some(v) => match v.as_array() {
            None => {
                violations.push(format!(
                    "{display}: projects.roots: expected an array of strings"
                ));
                Vec::new()
            }
            Some(items) => {
                let mut roots: Vec<PathBuf> = Vec::new();
                // Normalized component sequence -> first claiming index.
                // Collecting components collapses trailing and doubled
                // separators and `.` segments, so "/a/b/", "/a/b" and
                // "/a//b" are one folder for the duplicate rule.
                let mut claimed: HashMap<PathBuf, usize> = HashMap::new();
                for (i, item) in items.iter().enumerate() {
                    let Some(s) = item.as_str() else {
                        violations
                            .push(format!("{display}: projects.roots[{i}]: expected a string"));
                        continue;
                    };
                    if s.is_empty() {
                        violations
                            .push(format!("{display}: projects.roots[{i}]: must not be empty"));
                        continue;
                    }
                    let p = Path::new(s);
                    if !p.is_absolute() {
                        violations.push(format!(
                            "{display}: projects.roots[{i}]: must be an absolute path"
                        ));
                        continue;
                    }
                    // Rejected at startup, not per write: normalization
                    // RETAINS `..` components (lexical, no filesystem
                    // access), so a root like `/srv/work/../projects`
                    // would match no project path ever — containment
                    // compares component sequences, and a retained `..`
                    // never appears in a written path. Failing here puts
                    // the operator's typo in the load error instead of
                    // every subsequent opinion frame.
                    if p.components().any(|c| c == std::path::Component::ParentDir) {
                        violations.push(format!(
                            "{display}: projects.roots[{i}]: must not contain `..` components"
                        ));
                        continue;
                    }
                    // Bytes the project-path grammar forbids can never
                    // match: `split_path` rejects any project path
                    // containing `\` (Windows separator ambiguity) or NUL,
                    // so a root holding either is inert — startup succeeds
                    // yet no project can ever claim it. Fail at startup,
                    // naming the index (never echoing the value).
                    if s.contains('\\') || s.contains('\0') {
                        violations.push(format!(
                            "{display}: projects.roots[{i}]: must not contain `\\` or NUL bytes"
                        ));
                        continue;
                    }
                    let norm: PathBuf = p.components().collect();
                    if let Some(j) = claimed.get(&norm) {
                        violations.push(format!(
                            "{display}: projects.roots[{i}]: duplicates projects.roots[{j}]"
                        ));
                        continue;
                    }
                    claimed.insert(norm.clone(), i);
                    roots.push(norm);
                }
                roots
            }
        },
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
        database: DatabaseSettings { url: database_url },
        server: ServerSettings { listen },
        projects: ProjectsSettings { roots },
    })
}

/// Shape-validate `server.listen`, returning a violation message on
/// rejection. Grammar: `host ":" port`, host either a bracketed IPv6
/// literal (`[::1]` — brackets required, the unbracketed form is ambiguous
/// against the port separator and fails) or a hostname-safe token
/// (letters/digits/`-`/`.`, no whitespace, control chars, or other
/// punctuation); port a u16. Port `0` is its own message: it parses, but
/// means "any free port" and would silently break the fixed-port pairing
/// the client bundle assumes. Messages never echo the value.
fn listen_shape(s: &str) -> Option<String> {
    let bad = || "expected a host:port pair (e.g. \"127.0.0.1:8765\")".to_string();
    // The port separator is the LAST colon; a host containing colons must
    // arrive bracketed, so an unbracketed IPv6 splits into a host that is
    // not hostname-safe and fails below.
    let Some((host, port)) = s.rsplit_once(':') else {
        return Some(bad());
    };
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Some(bad());
    }
    let host_ok = if let Some(inner) = host.strip_prefix('[') {
        match inner.strip_suffix(']') {
            Some(inner) => inner.parse::<std::net::Ipv6Addr>().is_ok(),
            None => false,
        }
    } else {
        !host.contains(':')
            && !host.starts_with('-')
            && !host.ends_with('-')
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
    };
    if !host_ok {
        return Some(bad());
    }
    // Digits-only gate before parse::<u16>: Rust's integer parse accepts a
    // leading `+`, and "+8765" would then bind-fail at startup instead of
    // failing the contract here.
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return Some(bad());
    }
    match port.parse::<u16>() {
        Ok(0) => Some("port must not be 0".to_string()),
        Ok(_) => None,
        Err(_) => Some(bad()),
    }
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
    // A query or fragment is refused, not inserted-around: the provider
    // appends /chat/completions to the whole string, and a base URL
    // carrying one would misroute every turn (the same grammar stance
    // `database.url` takes against `?`).
    if u.query().is_some() || u.fragment().is_some() {
        return None;
    }
    (matches!(u.scheme(), "http" | "https") && !u.host_str().unwrap_or_default().is_empty())
        .then(|| u.as_str().to_owned())
}

/// Shape-validate a supplied `database.url`, returning the path part after
/// the literal `sqlite://` prefix. Every error names the key (at the call
/// site) and echoes at most an RFC-3986-alphabet scheme token — the
/// credential-no-echo discipline of `llm.url` (`postgres://user:pw@h/db`
/// may say `postgres`, never `pw`). Escapes need no special handling:
/// TOML decodes them into real chars before this sees the value.
fn database_url_shape(s: &str) -> Result<&str, String> {
    if s.is_empty() {
        return Err("must not be empty".to_string());
    }
    if s.starts_with(char::is_whitespace) || s.ends_with(char::is_whitespace) {
        return Err("must not have leading or trailing whitespace".to_string());
    }
    if s.contains(char::is_control) {
        return Err("must not contain control characters".to_string());
    }
    let part = match s.strip_prefix("sqlite://") {
        Some(part) => part,
        None => {
            // A one-slash `sqlite:/path` typo deserves its own message: it
            // uses the one supported scheme, just malformed — calling that
            // an "unsupported scheme" sends the reader to the wrong fix.
            return Err(match scheme_token(s) {
                Some("sqlite") => {
                    "expected the `sqlite://` prefix (two slashes before the path)".to_string()
                }
                Some(token) => {
                    format!("unsupported scheme `{token}`, expected the `sqlite://` prefix")
                }
                None => "expected the `sqlite://` prefix".to_string(),
            });
        }
    };
    if part.is_empty() {
        return Err("must not be empty: the path part after sqlite:// is empty".to_string());
    }
    check_literal_path(part)?;
    Ok(part)
}

/// The `?`/`#`/`%`/`:memory:` denylist — sqlx's parser percent-decodes the
/// filename and splits the query at `?`, and special-cases exactly
/// `:memory:`; those characters are silent path-substitution channels.
/// Applied to the supplied path part AND to the reconstructed absolute
/// value (design D5: the resolve-time cwd can reintroduce them).
fn check_literal_path(part: &str) -> Result<(), String> {
    if part.contains(['?', '#', '%']) {
        return Err("must not contain `?`, `#`, or `%`".to_string());
    }
    if part == ":memory:" {
        return Err("the in-memory path part `:memory:` is not supported".to_string());
    }
    Ok(())
}

/// The RFC 3986 scheme token present at the head (`scheme:`), if any.
/// Restricted to the scheme alphabet on purpose: the token is echo-safe —
/// it can never carry userinfo, a secret, or control characters.
fn scheme_token(s: &str) -> Option<&str> {
    let (head, _) = s.split_once(':')?;
    head.chars().next()?.is_ascii_alphabetic().then_some(())?;
    head.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        .then_some(head)
}

/// Anchor a relative path part at the resolve-time cwd (the `log.path`
/// rule) and drop `.` (CurDir) components, so the default `./dev.db`
/// yields exactly `<cwd>/dev.db`. Returns the reconstructed
/// `sqlite://<abs>` string plus the absolute path. The denylist re-checks
/// the reconstructed value: a cwd introducing a rejected character fails
/// startup naming the key.
fn absolutize(cwd: &Path, part: &str) -> Result<(String, PathBuf), String> {
    let joined = if Path::new(part).is_absolute() {
        PathBuf::from(part)
    } else {
        cwd.join(part)
    };
    let abs: PathBuf = joined
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect();
    let abs_str = abs.to_str().ok_or("the resolved path is not valid UTF-8")?;
    check_literal_path(abs_str)?;
    Ok((format!("sqlite://{abs_str}"), abs))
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
    database: Option<RawDatabase>,
    server: Option<RawServer>,
    projects: Option<RawProjects>,
    #[serde(flatten)]
    rest: HashMap<String, toml::Value>,
}

/// Deliberately NOT `Debug` (same reason as `RawLlm`).
#[derive(Default, Deserialize)]
#[serde(default)]
struct RawProjects {
    roots: Option<toml::Value>,
    #[serde(flatten)]
    rest: HashMap<String, toml::Value>,
}

/// Deliberately NOT `Debug` (same reason as `RawLlm`).
#[derive(Default, Deserialize)]
#[serde(default)]
struct RawServer {
    listen: Option<toml::Value>,
    #[serde(flatten)]
    rest: HashMap<String, toml::Value>,
}

/// Deliberately NOT `Debug` (same reason as `RawLlm`).
#[derive(Default, Deserialize)]
#[serde(default)]
struct RawDatabase {
    url: Option<toml::Value>,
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
            database: DatabaseSettings {
                url: "sqlite:///test/dev.db".into(),
            },
            server: ServerSettings {
                listen: DEFAULT_LISTEN.into(),
            },
            projects: ProjectsSettings { roots: vec![] },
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
    fn whitespace_only_key_is_absent_and_padded_key_is_trimmed() {
        // A whitespace-only key is operator silence, not a credential:
        // untrimmed it passes the key gate and 401s every turn silently.
        let dir = with_config("wskey", "[llm]\nkey = \"   \\t \"\n");
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert!(s.llm.key.is_none());
        let dir = with_config("padkey", "[llm]\nkey = \" sk-mid-padded \"\n");
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert_eq!(s.llm.key.unwrap().expose(), "sk-mid-padded");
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
    fn url_with_query_or_fragment_fails() {
        // The provider appends /chat/completions to the whole string, so
        // a query would SWALLOW the operation path (turn misroutes to
        // /v1 with query "x/chat/completions"). Refused at resolution,
        // same stance as database.url against `?`.
        for bad in ["http://127.0.1.1:9/v1?tenant=x", "https://x.test/v1#f"] {
            let dir = with_config(
                &format!("qf-{}", bad.len()),
                &format!("[llm]\nurl = \"{bad}\"\n"),
            );
            let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
            assert!(e.to_string().contains("llm.url"), "{bad:?}: {e}");
        }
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
        // llm-turn review F4: the example ships the key COMMENTED, so a
        // copy-without-edit is genuinely keyless and POST /turn answers the
        // clean 503 key-name refusal — the example's safe default.
        assert!(s.llm.key.is_none(), "example ships no key value");
        // server-block-store 2.6: the [database] section is present with
        // keys commented, so resolution lands on the compiled default
        // absolutized against the (here: root) resolution cwd.
        assert_eq!(s.database.url, "sqlite:///dev.db");
        // walking-skeleton 2.3: same for the [server] section — present,
        // keys commented, default listen.
        assert_eq!(s.server.listen, DEFAULT_LISTEN);
    }

    // ---- [database] (server-block-store) ----

    #[test]
    fn database_absent_yields_absolutized_default() {
        let dir = fixture_dir("db-absent");
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert_eq!(s.database.url, format!("sqlite://{}/dev.db", dir.display()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn database_relative_file_value_absolutizes_without_dot() {
        // Spec "Relative supplied path is absolutized" + task 2.3:
        // `./dev.db` yields exactly <cwd>/dev.db, no `.` component.
        let dir = with_config("db-rel", "[database]\nurl = \"sqlite://./alt.db\"\n");
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert_eq!(s.database.url, format!("sqlite://{}/alt.db", dir.display()));
        assert!(!s.database.url.contains("/./"), "{}", s.database.url);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn database_url_non_string_fails_without_echoing() {
        let dir = with_config("db-type", "[database]\nurl = 4242\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("database.url: expected a string"), "{msg}");
        assert!(!msg.contains("4242"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn database_url_empty_and_prefix_only_fail() {
        for bad in ["", "sqlite://"] {
            let dir = with_config(
                &format!("db-empty-{}", bad.len()),
                &format!("[database]\nurl = \"{bad}\"\n"),
            );
            let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
            let msg = e.to_string();
            assert!(msg.contains("database.url"), "{bad:?}: {msg}");
            assert!(msg.contains("must not be empty"), "{bad:?}: {msg}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn database_url_schemeless_names_required_prefix() {
        let dir = with_config("db-noscheme", "[database]\nurl = \"./dev.db\"\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("database.url"), "{msg}");
        assert!(msg.contains("sqlite://"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn database_url_unsupported_scheme_echoes_only_the_token() {
        // Mirror of the llm.url credential tests: the scheme names itself,
        // the userinfo remainder never appears.
        let dir = with_config(
            "db-scheme",
            "[database]\nurl = \"postgres://user:SENTINEL-DB@h/db\"\n",
        );
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("database.url"), "{msg}");
        assert!(msg.contains("postgres"), "{msg}");
        assert!(!msg.contains("SENTINEL-DB"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn database_url_one_slash_typo_names_the_real_mistake() {
        // `sqlite:/path` uses the one supported scheme: the error must point
        // at the missing slash, not the wrong fix of an unsupported scheme.
        let dir = with_config(
            "db-oneslash",
            "[database]\nurl = \"sqlite:/tmp/SENTINEL-DB.db\"\n",
        );
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("database.url"), "{msg}");
        assert!(msg.contains("two slashes"), "{msg}");
        assert!(!msg.contains("unsupported"), "{msg}");
        assert!(!msg.contains("SENTINEL-DB"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn database_url_control_chars_and_edge_whitespace_fail_raw_or_escaped() {
        // Raw tab is legal TOML inside a basic string; the \\t and \\uXXXX
        // forms are decoded by TOML into the same control char. All must
        // fail, and the value's sentinel must appear nowhere.
        for bad in [
            "sqlite:///a\tb/SENTINEL-DB.db",
            "sqlite:///a\\tb/SENTINEL-DB.db",
            "sqlite:///a\\u0001b/SENTINEL-DB.db",
            " sqlite://./dev.db",
            "\\tsqlite://./dev.db",
            "sqlite://./dev.db ",
        ] {
            let dir = with_config(
                &format!("db-ctrl-{}", bad.len()),
                &format!("[database]\nurl = \"{bad}\"\n"),
            );
            let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
            let msg = e.to_string();
            assert!(msg.contains("database.url"), "{bad:?}: {msg}");
            assert!(!msg.contains("SENTINEL-DB"), "{bad:?}: {msg}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn database_url_parser_substitution_characters_rejected() {
        // sqlx percent-decodes and query-splits: `?`, `#`, `%`, and the
        // exact `:memory:` path part are rejected at shape validation.
        for bad in [
            "sqlite:///a/b?mode=ro",
            "sqlite:///a%2Fb.db",
            "sqlite:///a#b.db",
            "sqlite://:memory:",
        ] {
            let dir = with_config(
                &format!("db-deny-{}", bad.len()),
                &format!("[database]\nurl = \"{bad}\"\n"),
            );
            let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
            let msg = e.to_string();
            assert!(msg.contains("database.url"), "{bad:?}: {msg}");
            assert!(!msg.contains("mode=ro"), "{bad:?}: {msg}");
            assert!(!msg.contains("%2F"), "{bad:?}: {msg}");
            assert!(!msg.contains("#b.db"), "{bad:?}: {msg}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn database_interior_whitespace_resolves_through_the_probe() {
        // Task 2.2: asserted against the probe passing (the location is
        // really created and written), not just the shape.
        let dir = fixture_dir("db-space");
        let spaced = dir.join("My Projects");
        let url = format!("sqlite://{}/dev.db", spaced.display());
        std::fs::write(
            dir.join("volhv.toml"),
            format!("[database]\nurl = \"{url}\"\n"),
        )
        .unwrap();
        let s = resolve_at(&dir, FileSelection::Default).expect("interior space is legal");
        assert_eq!(s.database.url, url, "absolute supplied value is verbatim");
        assert!(spaced.is_dir(), "probe created the parent directory");
        let leftovers: Vec<_> = std::fs::read_dir(&spaced)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".volhv-write-probe")
            })
            .collect();
        assert!(leftovers.is_empty(), "probe cleaned up: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolved_database_url_survives_sqlx_parser_verbatim() {
        // Task 2.3: the stored string goes to SqliteConnectOptions::from_str
        // without further rewriting — the round-trip keeps the filename.
        use std::str::FromStr;
        let dir = fixture_dir("db-fromstr");
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        let opts = sqlx::sqlite::SqliteConnectOptions::from_str(&s.database.url)
            .expect("resolved url parses");
        assert_eq!(opts.get_filename(), dir.join("dev.db").as_path());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cwd_with_rejected_characters_names_database_url() {
        // Design D5: absolutization re-checks the denylist — the cwd itself
        // can introduce a substitution character. Default and supplied
        // values are both anchored against it.
        for (name, ch) in [("pct", '%'), ("que", '?'), ("frag", '#')] {
            let dir = std::env::temp_dir()
                .join(format!("volhv-db-cwd-{name}{ch}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
            let msg = e.to_string();
            assert!(msg.contains("database.url"), "{ch}: {msg}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn database_unwritable_supplied_location_names_the_key() {
        if running_as_root() {
            eprintln!("skipping as root: /proc and mode 000 are not enforced for uid 0");
            return;
        }
        // Parent cannot be created…
        let dir = fixture_dir("db-unwritable");
        std::fs::write(
            dir.join("volhv.toml"),
            "[database]\nurl = \"sqlite:///proc/volhv-nope/dev.db\"\n",
        )
        .unwrap();
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        assert!(e.to_string().contains("database.url"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);

        // …and the create_dir_all-Ok-for-existing trap: an existing
        // mode-000 parent must fail the write probe (mirrors log.path).
        let dir = fixture_dir("db-locked");
        let locked = dir.join("locked");
        std::fs::create_dir(&locked).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::write(
            dir.join("volhv.toml"),
            format!(
                "[database]\nurl = \"sqlite://{}/dev.db\"\n",
                locked.display()
            ),
        )
        .unwrap();
        let outcome = resolve_at(&dir, FileSelection::Default);
        // Cleanup before asserting (test hygiene, as in the log-path twin).
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let e = outcome.unwrap_err();
        assert!(e.to_string().contains("database.url"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_only_cwd_without_config_resolves_database_default() {
        // Spec: the compiled default is never probed — a read-only working
        // directory must not break resolution for a store nothing opens yet.
        if running_as_root() {
            eprintln!("skipping as root: mode bits are not enforced for uid 0");
            return;
        }
        let dir = fixture_dir("db-readonly");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let outcome = resolve_at(&dir, FileSelection::Default);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let s = outcome.expect("unprobed default survives a read-only cwd");
        assert_eq!(s.database.url, format!("sqlite://{}/dev.db", dir.display()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_key_in_database_names_the_dotted_path() {
        let dir = with_config("db-typo", "[database]\nurs = \"SENTINEL-DK\"\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(
            msg.contains("unrecognized settings key: database.urs"),
            "{msg}"
        );
        assert!(!msg.contains("SENTINEL-DK"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn database_violations_batch_with_the_rest() {
        let dir = with_config(
            "db-batch",
            "top_level_junk = 1\n[database]\nurl = \"postgres://user:SENTINEL-DB@h/db\"\nbogus = 1\n",
        );
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        for needle in ["top_level_junk", "database.bogus", "database.url"] {
            assert!(msg.contains(needle), "{needle} missing from: {msg}");
        }
        assert!(msg.contains("postgres"), "{msg}");
        assert!(!msg.contains("SENTINEL-DB"), "{msg}");
        assert_eq!(e.violations.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- [server] (walking-skeleton) ----

    #[test]
    fn server_absent_yields_default_listen() {
        // Spec scenario "Absent section keeps the loopback default".
        let dir = fixture_dir("srv-absent");
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert_eq!(s.server.listen, "127.0.0.1:8765");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_file_value_passes_through() {
        // Spec scenario "File overrides the listen default".
        let dir = with_config("srv-file", "[server]\nlisten = \"127.0.0.1:9000\"\n");
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert_eq!(s.server.listen, "127.0.0.1:9000");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn listen_non_string_fails_without_echoing() {
        // Spec scenario "Non-string listen rejected": names the key, says
        // "expected a string", the offending value never appears.
        let dir = with_config("srv-type", "[server]\nlisten = 8765\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("server.listen: expected a string"), "{msg}");
        assert!(!msg.contains("8765"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn listen_empty_or_whitespace_fails() {
        for blank in ["", "   ", "\t"] {
            let dir = with_config(
                &format!("srv-blank-{:?}", blank),
                &format!("[server]\nlisten = \"{blank}\"\n"),
            );
            let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
            let msg = e.to_string();
            assert!(msg.contains("server.listen"), "{blank:?}: {msg}");
            assert!(msg.contains("must not be empty"), "{blank:?}: {msg}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn listen_unparsable_fails_without_echoing() {
        // Spec scenario "Garbage listen rejected" plus the shape corners:
        // bad port, empty/illegal host, unbracketed IPv6 (ambiguous against
        // the port separator), non-numeric port. The sentinel host must not
        // appear in any message.
        for bad in [
            "localhost:87x",
            "sen-tinel.test:87x",
            "127.0.0.1:99999",
            ":8765",
            "127.0.0.1",
            "::1:8765",
            "[::1]",
            "[::1:8765",
            "bad host:8765",
            " 127.0.0.1:8765",
        ] {
            let dir = with_config(
                &format!("srv-bad-{}", bad.len()),
                &format!("[server]\nlisten = \"{bad}\"\n"),
            );
            let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
            let msg = e.to_string();
            assert!(msg.contains("server.listen"), "{bad:?}: {msg}");
            assert!(!msg.contains("sen-tinel"), "{bad:?}: {msg}");
            assert!(!msg.contains("99999"), "{bad:?}: {msg}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn listen_port_zero_fails() {
        // Spec scenario "Port zero rejected": it parses, but means "any free
        // port" — separate message.
        let dir = with_config("srv-zero", "[server]\nlisten = \"127.0.0.1:0\"\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("server.listen"), "{msg}");
        assert!(msg.contains("port must not be 0"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn named_hosts_and_ip_forms_resolve() {
        // The spec's "host-port pair" admits names (bind-time resolution is
        // group 6's job) and both IP families; bracketed IPv6 is the literal.
        for good in [
            "localhost:9000",
            "0.0.0.0:1",
            "[::1]:80",
            "[0:0:0:0:0:0:0:1]:8765",
            "example.internal:8765",
        ] {
            let dir = with_config(
                &format!("srv-good-{}", good.len()),
                &format!("[server]\nlisten = \"{good}\"\n"),
            );
            let s = resolve_at(&dir, FileSelection::Default).unwrap_or_else(|e| {
                panic!("{good:?} must resolve: {e}");
            });
            assert_eq!(s.server.listen, *good);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn unknown_key_in_server_names_the_dotted_path() {
        // The rest-scan extension (mirror of the database task): `server.<bogus>`
        // fails startup naming the dotted path, value never echoed.
        let dir = with_config("srv-typo", "[server]\nlistin = \"SENTINEL-SL\"\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(
            msg.contains("unrecognized settings key: server.listin"),
            "{msg}"
        );
        assert!(!msg.contains("SENTINEL-SL"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_violations_batch_with_the_rest() {
        // Fail-fast discipline: the listen violation joins the existing
        // batch, everything reported in one pass.
        let dir = with_config(
            "srv-batch",
            "[llm]\nurl = \"nope\"\n[server]\nlisten = 8765\nbogus = 1\n",
        );
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        for needle in ["llm.url", "server.listen", "server.bogus"] {
            assert!(msg.contains(needle), "{needle} missing from: {msg}");
        }
        assert_eq!(e.violations.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn projects_absent_resolves_empty_and_startable() {
        // Spec scenario "Default is empty and startable": no section, an
        // empty roots list, and an empty section all resolve to no roots
        // — project creation will refuse, but startup must not.
        let dir = fixture_dir("proj-absent");
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert!(s.projects.roots.is_empty());
        std::fs::write(dir.join("volhv.toml"), "[projects]\n").unwrap();
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert!(s.projects.roots.is_empty());
        std::fs::write(dir.join("volhv.toml"), "[projects]\nroots = []\n").unwrap();
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert!(s.projects.roots.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn declared_roots_resolve_normalized_and_need_no_existence() {
        // Spec scenario "Declared roots resolve as given", plus the two
        // grammar corners: trailing/doubled separators normalize away
        // (comparison is component-wise) and no filesystem access is
        // made — these paths do not exist on this machine.
        let dir = with_config(
            "proj-declared",
            "[projects]\nroots = [\"/srv/work\", \"/srv/second/\", \"/\"]\n",
        );
        let s = resolve_at(&dir, FileSelection::Default).unwrap();
        assert_eq!(
            s.projects.roots,
            vec![
                PathBuf::from("/srv/work"),
                PathBuf::from("/srv/second"),
                PathBuf::from("/"),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn roots_not_an_array_fails() {
        let dir = with_config("proj-shape", "[projects]\nroots = \"/srv/SENTINEL-PR\"\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(
            msg.contains("projects.roots: expected an array of strings"),
            "{msg}"
        );
        assert!(!msg.contains("SENTINEL-PR"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_string_root_entry_names_index_without_echoing() {
        let dir = with_config("proj-type", "[projects]\nroots = [\"/ok\", 4242]\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(
            msg.contains("projects.roots[1]: expected a string"),
            "{msg}"
        );
        assert!(!msg.contains("4242"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_root_entry_fails() {
        let dir = with_config("proj-empty", "[projects]\nroots = [\"\"]\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(
            msg.contains("projects.roots[0]: must not be empty"),
            "{msg}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_root_refused_naming_index_without_echoing() {
        // Spec scenario "Relative root refused at startup".
        let dir = with_config("proj-rel", "[projects]\nroots = [\"work/stuff\"]\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(
            msg.contains("projects.roots[0]: must be an absolute path"),
            "{msg}"
        );
        assert!(!msg.contains("work/stuff"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parent_component_root_refused_at_startup() {
        // A retained `..` would match no project path ever (containment
        // is component-wise and written paths carry no `..`), so the
        // typo fails at load — naming the index, echoing no path.
        let dir = with_config(
            "proj-parent",
            "[projects]\nroots = [\"/srv/work/../projects\"]\n",
        );
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(
            msg.contains("projects.roots[0]: must not contain `..` components"),
            "{msg}"
        );
        assert!(!msg.contains("/srv/work"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_after_normalization_refused() {
        // "/a/b/", "/a//b" and "/a/b" name ONE folder: the later claims
        // fail, naming both indices, echoing no path.
        let dir = with_config(
            "proj-dup",
            "[projects]\nroots = [\"/a/b\", \"/a/b/\", \"/a//b\", \"/a/c\"]\n",
        );
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(
            msg.contains("projects.roots[1]: duplicates projects.roots[0]"),
            "{msg}"
        );
        assert!(
            msg.contains("projects.roots[2]: duplicates projects.roots[0]"),
            "{msg}"
        );
        assert!(!msg.contains("/a/b"), "{msg}");
        assert_eq!(e.violations.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_key_in_projects_names_the_dotted_path() {
        let dir = with_config("proj-typo", "[projects]\nrooots = [\"/ok\"]\n");
        let e = resolve_at(&dir, FileSelection::Default).unwrap_err();
        let msg = e.to_string();
        assert!(
            msg.contains("unrecognized settings key: projects.rooots"),
            "{msg}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
