//! `volhv serve` (walking-skeleton design D1/D6, task 6.6): boot the sync
//! surface from resolved settings. Order is the contract — store → doc
//! replay → bind: an unusable database aborts with no port bound, so a
//! misconfigured server never half-listens on the configured address.

use crate::app::AppState;
use crate::provider::HttpProvider;
use crate::settings::Settings;
use crate::store::BlockStore;
use std::sync::Arc;
use tokio::net::TcpListener;

pub async fn run(settings: &Settings, web_dist: Option<std::path::PathBuf>) -> Result<(), String> {
    let store = Arc::new(
        BlockStore::open(settings)
            .await
            .map_err(|e| format!("database unavailable: {e}"))?,
    );
    // The runtime provider is the real HTTP client built from resolved
    // settings (llm-turn 5.4); the scripted test stand-in lives only in
    // tests and examples now. The key-presence gate (D5) answers from this
    // same object's accessor on every submission.
    let provider = Arc::new(HttpProvider::from_settings(&settings.llm));
    let state = Arc::new(
        AppState::with_project_roots(store, provider, settings.projects.roots.clone())
            .await
            .map_err(|e| format!("doc replay failed: {e}"))?,
    );

    // Bind last (see module docs). `resolve()` validated the host-port
    // SHAPE; named hosts resolve here, at bind time, exactly as the
    // settings module docs promise.
    let listener = bind_listen(&settings.server.listen).await?;
    let local = listener
        .local_addr()
        .map_err(|e| format!("bound address unreadable: {e}"))?;
    tracing::info!(target: "volhv", addr = %local, "serving sync surface");

    // Default asset root: the workspace build output; `--dist` overrides
    // (packaged installs point it wherever dist lands).
    let dist = web_dist.unwrap_or_else(|| "web/dist".into());
    if !dist.join("index.html").is_file() {
        tracing::warn!(target: "volhv", dist = %dist.display(), "no client build to serve (run pnpm build in web/)");
    }
    axum::serve(listener, state.router_with_web(Some(dist)))
        .with_graceful_shutdown(shutdown(state.clone()))
        .await
        .map_err(|e| format!("server error: {e}"))
}

/// Graceful drain window: after Ctrl-C, open requests get this long to
/// finish; WS peers are then cut (they reconnect elsewhere — replicas are
/// disposable by design, and an open tab would otherwise hold shutdown
/// forever).
const DRAIN_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

/// Resolve a listen string to a bound listener, honoring the settings
/// grammar: numeric addresses resolve directly, named hosts (e.g.
/// `localhost:8765`, "named hosts accepted") resolve via DNS at bind
/// time; every resolved address is tried in order (v6 before v4 is the
/// resolver's order) and the first success wins.
pub async fn bind_listen(listen: &str) -> Result<TcpListener, String> {
    use std::net::ToSocketAddrs as _;
    let addrs: Vec<std::net::SocketAddr> = listen
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve listen address {listen}: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("listen address {listen} resolves to nothing"));
    }
    let mut bound = None;
    for addr in addrs {
        match TcpListener::bind(addr).await {
            Ok(l) => {
                bound = Some(l);
                break;
            }
            Err(e) => {
                tracing::debug!(target: "volhv", addr = %addr, error = %e, "bind attempt failed");
            }
        }
    }
    bound.ok_or_else(|| format!("cannot bind any address for {listen}"))
}

async fn shutdown(state: Arc<AppState>) {
    // One Ctrl-C starts the stop; the process owns no half-written state
    // (every commit was a completed transaction). A handler-registration
    // failure must NOT fall through into the drain — a server that
    // self-stops 5 s after boot behind honest-looking log lines is worse
    // than one that keeps serving; retry until the handler lands.
    loop {
        match tokio::signal::ctrl_c().await {
            Ok(()) => break,
            Err(e) => {
                tracing::error!(target: "volhv", error = %e, "cannot register Ctrl-C handler; retrying");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
    }
    tracing::info!(target: "volhv", "shutdown signal received; draining");
    // Stop CLAIMING new turns immediately (POST /turn → 503): during the
    // window the listener is still up, and a turn accepted here would be
    // cancelled half-streamed when the runtime drops — an orphan prompt
    // with no response and no code-3.
    state.set_draining();
    // Give the in-flight turn (if any) the window to land its commit,
    // bounded: a provider that ignores the clock must not outrun shutdown.
    let deadline = tokio::time::Instant::now() + DRAIN_WINDOW;
    while state.turn_in_flight() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    if state.turn_in_flight() {
        tracing::warn!(target: "volhv", "drain window elapsed with a turn still in flight; cutting");
    } else {
        tracing::info!(target: "volhv", "drain complete; closing");
    }
    // The cut the log line promises: hyper's graceful_shutdown is a no-op
    // on upgraded connections (hyper 1.13.0, UpgradeableConnection), so
    // without this the open tab would hold the process forever.
    state.begin_shutdown();
}
