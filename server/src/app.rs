//! Application state, turn lifecycle, and HTTP surface (walking-skeleton
//! design D6). One state type feeds both halves of the server: the `/ws`
//! sync relay and the JSON API (`POST /turn`, `GET /blocks`, `GET
//! /blocks/:id`). Committed block *content* answers from SQLite here and
//! never from the sync stream — the immutability boundary by architecture.

use crate::context;
use crate::doc::DocService;
use crate::provider::{CompletionMeta, ProviderError, ProviderEvent, SharedProvider, Usage};
use crate::store::{Block, BlockDraft, BlockId, BlockKind, BlockStore, StoreError};
use crate::sync;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{self, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::value::RawValue;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Turn-text batching cadence (design D3): a token chunk every ~100 ms on
/// the wire, no matter how fast the provider streams.
pub const BATCH_PERIOD: Duration = Duration::from_millis(100);

pub struct AppState {
    pub service: Arc<DocService>,
    pub store: Arc<BlockStore>,
    provider: SharedProvider,
    /// D6 "one turn in flight": every submission path that starts a turn
    /// must win this compare-exchange or commit nothing.
    busy: AtomicBool,
    /// Set the moment Ctrl-C arrives: the listener is still up for the
    /// drain window, but the server stops CLAIMING new turns (POST /turn
    /// → 503), so no turn can be spawned that the runtime shutdown would
    /// cancel half-streamed (orphan prompt: row without response, no
    /// code-3). Turns already in flight are waited for, bounded by the
    /// drain window.
    draining: AtomicBool,
    /// Drain-window cut for upgraded WS peers: hyper's `graceful_shutdown`
    /// is a no-op once a connection is upgraded (hyper 1.13.0,
    /// `UpgradeableConnection::graceful_shutdown`), so the server needs its
    /// own signal to stop replicas when the drain window elapses.
    shutdown: tokio::sync::watch::Sender<bool>,
    /// A `watch::Sender::send` with NO live receivers does not store the
    /// value (the `SendError` carries it back). This anchor receiver keeps
    /// the channel permanently subscribed so `begin_shutdown` always
    /// records the cut — a later joiner's entry-check then sees `true`
    /// even when no peer was connected at shutdown time.
    _shutdown_anchor: tokio::sync::watch::Receiver<bool>,
}

impl AppState {
    /// Explicit assembly (tests assemble a DocService with custom ephemeral
    /// timing before wiring the surface).
    pub fn new(service: Arc<DocService>, store: Arc<BlockStore>, provider: SharedProvider) -> Self {
        let (shutdown, _shutdown_anchor) = tokio::sync::watch::channel(false);
        Self {
            service,
            store,
            provider,
            busy: AtomicBool::new(false),
            draining: AtomicBool::new(false),
            shutdown,
            _shutdown_anchor,
        }
    }

    /// Boot the doc service over `store` and wire the provider (no
    /// declared project roots: the opinion lane then accepts no NEW
    /// project path — see `with_settings`).
    pub async fn open(
        store: Arc<BlockStore>,
        provider: SharedProvider,
    ) -> Result<Self, StoreError> {
        Self::with_project_roots(store, provider, Vec::new()).await
    }

    /// `open` with resolved `[projects] roots` (sessions change D1/D3):
    /// production boot (`serve`) passes `settings.projects.roots`; the
    /// opinion lane validates project paths against exactly this list.
    pub async fn with_project_roots(
        store: Arc<BlockStore>,
        provider: SharedProvider,
        project_roots: Vec<std::path::PathBuf>,
    ) -> Result<Self, StoreError> {
        let mut service = DocService::open(store.clone()).await?;
        service.with_project_roots(project_roots);
        let service = Arc::new(service);
        let (shutdown, _shutdown_anchor) = tokio::sync::watch::channel(false);
        Ok(Self {
            service,
            store,
            provider,
            busy: AtomicBool::new(false),
            draining: AtomicBool::new(false),
            shutdown,
            _shutdown_anchor,
        })
    }

    /// Drain elapsed: tell every upgraded WS peer to go. Replicas
    /// reconnect elsewhere — cutting them is what lets `serve` return while
    /// a browser tab is open.
    pub fn begin_shutdown(&self) {
        // The anchor receiver keeps this send always storing the value for
        // later subscribers, so it cannot fail while `self` is alive.
        let _ = self.shutdown.send(true);
    }

    /// One peer's subscription to the drain-window cut.
    pub fn shutdown_signal(&self) -> tokio::sync::watch::Receiver<bool> {
        self.shutdown.subscribe()
    }

    /// Resolves once the drain cut has fired. The value is checked before
    /// waiting because a receiver subscribing AFTER `begin_shutdown` never
    /// sees a change (watch marks the current value as seen at subscribe).
    pub async fn wait_shutdown(&self) {
        let mut rx = self.shutdown_signal();
        if !*rx.borrow_and_update() {
            let _ = rx.changed().await;
        }
    }

    /// The whole server surface: JSON API + WS relay, no assets.
    pub fn router(self: &Arc<Self>) -> Router {
        self.router_with_web(None)
    }

    /// The server surface plus, when a built client exists on disk, the
    /// static mount (design D6 / task 7.4): `web/dist` served from the
    /// server origin with an SPA fallback to `index.html`, the entry
    /// always `no-store` so a redeploy can never be shadowed by a cached
    /// bootstrap (hashed assets under /assets/ are content-addressed).
    pub fn router_with_web(self: &Arc<Self>, web_dist: Option<std::path::PathBuf>) -> Router {
        let api = Router::new()
            .route("/turn", post(post_turn))
            .route("/blocks", get(get_blocks))
            .route("/blocks/{id}", get(get_block))
            .route("/debug/context", get(debug_context))
            .with_state(self.clone())
            .merge(sync::router(self.clone()));
        let Some(dist) = web_dist.filter(|d| d.join("index.html").is_file()) else {
            return api;
        };
        use tower::ServiceBuilder;
        use tower_http::services::{ServeDir, ServeFile};
        use tower_http::set_header::SetResponseHeaderLayer;
        let statics = ServeDir::new(&dist).fallback(ServeFile::new(dist.join("index.html")));
        // Everything this mount answers that was NOT a real file is the
        // SPA entry — cache-suppress the whole mount; real files 200 with
        // tower-http's own semantics, and the no-store header on those is
        // harmless (the skeleton ships no cache-sensitive asset policy).
        let statics = ServiceBuilder::new()
            .layer(SetResponseHeaderLayer::overriding(
                axum::http::header::CACHE_CONTROL,
                http::HeaderValue::from_static("no-store"),
            ))
            .service(statics);
        api.fallback_service(statics)
    }

    fn try_begin_turn(&self) -> bool {
        self.busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    fn end_turn_slot(&self) {
        self.busy.store(false, Ordering::SeqCst);
    }

    /// True once the shutdown drain has begun (see the `draining` field).
    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::SeqCst)
    }

    /// Enter the drain: called by the shutdown sequence the instant
    /// Ctrl-C lands, before the busy-slot wait.
    pub fn set_draining(&self) {
        self.draining.store(true, Ordering::SeqCst);
    }

    /// Whether a turn currently owns the single slot (drain wait observes
    /// this).
    pub fn turn_in_flight(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }
}

type JsonRaw = RawValue;

// ---------------------------------------------------------------- POST /turn

#[derive(Deserialize)]
struct TurnRequest {
    #[serde(default)]
    parent: Option<String>,
    text: String,
}

async fn post_turn(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Content-Type gate: a cross-site form post (text/plain, the "simple
    // request" that skips preflight) must not reach the commit path. The
    // browser client always sends application/json; anything else is 400.
    if !headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(';')
                .next()
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "Content-Type must be application/json",
        );
    }
    // Manual parse: every rejection is a 400 with a reason, and the Json
    // extractor's default rejects would hide which rule fired.
    let req: TurnRequest = match serde_json::from_slice(&body) {
        Ok(req) => req,
        Err(e) => return api_error(StatusCode::BAD_REQUEST, &format!("malformed body: {e}")),
    };
    if req.text.trim().is_empty() {
        return api_error(StatusCode::BAD_REQUEST, "text must not be empty");
    }
    let parent_id = match req.parent.as_deref() {
        None => None,
        // A syntactically bogus id is a malformed submission (400); a
        // well-formed id that does not exist is unknown (404). Ids are
        // ULID text (server-block-store D4), so ULID syntax is the shape
        // check: a non-ULID can never name a block, malformed beats 404.
        Some(raw) => match raw.parse::<ulid::Ulid>() {
            Ok(_) => Some(raw.to_string()),
            Err(_) => {
                return api_error(StatusCode::BAD_REQUEST, "parent id is malformed");
            }
        },
    };
    if let Some(id) = &parent_id {
        match state.store.get(&id.to_string()).await {
            Ok(None) => return api_error(StatusCode::NOT_FOUND, "unknown parent block"),
            Ok(Some(_)) => {}
            // Store failure is never dressed up as "unknown".
            Err(e) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
        }
    }

    // Draining (post Ctrl-C): the socket is still up for the window, but
    // claiming a turn now would spawn work the runtime drop cancels
    // mid-stream — reject before anything is minted. Checked BEFORE the
    // key gate so the shutdown indication wins in every configuration
    // state (both refusals are 503; the message tells the operator which
    // state they hit).
    if state.is_draining() {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "server is shutting down");
    }
    // D5: no configured key is a misconfiguration, not a generation
    // failure — refuse after request validation and before the slot: no
    // orphaned prompt, no failure broadcast, no provider request. The
    // answer rides the provider-trait readiness accessor: a cheap read,
    // never a request. Names the settings key, never a value; 503 because
    // only the operator can fix it (distinct from the drain refusal by
    // message).
    if !state.provider.ready() {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "llm.key is not configured");
    }
    // D6: busy commits NOTHING — checked before the prompt block is minted.
    if !state.try_begin_turn() {
        return api_error(StatusCode::CONFLICT, "a turn is already in flight");
    }

    // The doc records the prompt's parent too (D6: attachment opinions
    // live in Loro); the block row carries it as the source of truth.
    let doc_parent = parent_id.as_ref().map(|p| p.to_string());
    let draft = BlockDraft {
        parent_id,
        kind: BlockKind::Prompt,
        payload: json_text(&req.text),
        // Provenance describes a generation, not a submission (design D4).
        provenance: None,
    };
    // From here the commit-and-turn is a SERVER-side commitment: axum drops
    // a handler future the moment the client disconnects, and a cancel at
    // the commit await would leak `busy` for the life of the process (every
    // later POST /turn 409) and could interrupt commit_with between the
    // speculative doc mutation and its row. So the whole sequence runs in a
    // task the connection cannot cancel, with the slot guard created before
    // that task's first .await; the handler exists only to report back.
    let (tx, rx) = tokio::sync::oneshot::channel();
    let held = state.clone();
    tokio::spawn(async move {
        let _slot = SlotRelease(held.clone());
        match held
            .service
            .commit_with(draft, |doc, id| place_block(doc, id, doc_parent.as_deref()))
            .await
        {
            Ok(prompt) => {
                let prompt_id = prompt.id.to_string();
                // The waiting client is served here; the turn continues
                // whether or not that wait is still alive.
                let _ = tx.send(Ok(prompt_id.clone()));
                run_turn(held, prompt_id).await;
            }
            Err(e) => {
                // Release before answering: a client retrying after the
                // error must not race the guard drop into a spurious 409.
                drop(_slot);
                let _ = tx.send(Err(map_commit_error(e)));
            }
        }
    });
    match rx.await {
        Ok(Ok(id)) => (StatusCode::ACCEPTED, Json(serde_json::json!({ "id": id }))).into_response(),
        Ok(Err(resp)) => resp,
        // Driver panicked: unwinding dropped its SlotRelease, so busy is
        // free again and the process stays usable.
        Err(_) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "turn driver died"),
    }
}

/// Releases the busy-turn slot when the turn's driver exits — Drop runs on
/// panic unwinding too. Owned by `post_turn`'s driver task for the whole
/// commit+run_turn lifetime.
struct SlotRelease(Arc<AppState>);

impl Drop for SlotRelease {
    fn drop(&mut self) {
        self.0.end_turn_slot();
    }
}

/// The provider stream's whole lifecycle (design D3 commit order): chunks
/// batch into ephemeral text; at stream end flush, commit the response
/// (block+placement+update atomically), then clear the turn key; a failed
/// stream commits nothing, clears the key, and broadcasts code-3. Runs
/// inside `post_turn`'s driver task, which holds the busy-slot guard for the
/// whole commit+turn lifetime — a client disconnect can reach neither this
/// future nor the prompt commit before it.
async fn run_turn(state: Arc<AppState>, prompt_id: String) {
    // Context assembly runs BEFORE the timing clock (context-turns D5):
    // t0 keeps measuring provider work only (the clock comment below is
    // contractual), and a walk failure takes the pre-stream failure route
    // — provider never called, nothing committed, ephemeral cleared,
    // code-3 broadcast; the committed prompt rides on as an off-path
    // orphan, exactly like a provider-side turn failure.
    let assembly = match context::assemble(&state.store, &prompt_id).await {
        Ok(assembly) => assembly,
        Err(e) => {
            tracing::warn!(target: "volhv", prompt_id = %prompt_id, error = %e,
                "context assembly failed");
            // Same clear-then-fail order as every other failure route:
            // peers must never see a failure for a key still growing.
            state.service.end_turn(&prompt_id);
            state.service.broadcast_turn_failure(&prompt_id);
            return;
        }
    };
    // The truncation marker is formatted HERE, at request build — the
    // assembler returns the drop count as data so `/debug/context` can
    // report the same assembly without the marker (sessions change D7).
    let mut messages = assembly.messages;
    if let Some(dropped) = assembly.dropped {
        messages.insert(0, context::truncation_marker(dropped));
    }
    // One monotonic clock (design D3): from generate to first Delta (the
    // provider's own work, pre-stream waits included) and to Done. The
    // provider contributes no timestamps.
    let t0 = tokio::time::Instant::now();
    let mut stream = state.provider.generate(&messages);
    let mut cumulative = String::new();
    let mut tick = tokio::time::interval(BATCH_PERIOD);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut failure: Option<ProviderError> = None;
    let mut ttft_ms: Option<u64> = None;
    let mut completion: Option<(CompletionMeta, u64)> = None;
    loop {
        tokio::select! {
            item = stream.next() => match item {
                Some(Ok(ProviderEvent::Delta(delta))) => {
                    let now = t0.elapsed().as_millis() as u64;
                    if ttft_ms.is_none() {
                        ttft_ms = Some(now);
                    }
                    cumulative.push_str(&delta);
                    state.service.batch_turn_text(&prompt_id, &cumulative);
                }
                Some(Ok(ProviderEvent::Done(meta))) => {
                    completion = Some((meta, t0.elapsed().as_millis() as u64));
                    break;
                }
                Some(Err(e)) => {
                    failure = Some(e);
                    break;
                }
                // A stream that ends with neither Done nor Err is a
                // transport failure, not a happy end (design D3): the
                // provider contract is Done-or-Err, so this is a broken
                // provider, never a success.
                None => {
                    failure = Some(ProviderError::Other(
                        "provider stream ended without a completion event".to_string(),
                    ));
                    break;
                }
            },
            _ = tick.tick() => state.service.flush_ephemeral(),
        }
    }

    if let Some(e) = failure {
        tracing::warn!(target: "volhv", prompt_id = %prompt_id, error = %e, "turn failed");
        state.service.end_turn(&prompt_id);
        state.service.broadcast_turn_failure(&prompt_id);
        return;
    }

    // Last partial batch lands BEFORE the commit frame, so a peer that
    // watched the stream saw the full text before the committed answer
    // arrived (byte-for-byte equal; spec scenario "stream end").
    state.service.flush_ephemeral();
    let (meta, total_ms) = completion.expect("success path breaks only at Done");
    // The D4 envelope, serialized from a struct: struct order IS wire
    // order (model, url, usage, timing, finish_reason — serde_json's Map
    // is a BTreeMap, json! would alphabetize), and absent values are
    // null, never guessed. Identity fields ride the provider accessors.
    let envelope = serde_json::to_string(&Provenance {
        model: state.provider.model(),
        url: state.provider.endpoint(),
        usage: meta.usage,
        timing: TimingMs { ttft_ms, total_ms },
        finish_reason: meta.finish_reason,
    })
    .expect("infallible");
    let draft = BlockDraft {
        parent_id: Some(prompt_id.parse().expect("prompt id round-trips")),
        kind: BlockKind::Response,
        payload: json_text(&cumulative),
        provenance: Some(envelope),
    };
    match state
        .service
        .commit_with(draft, |doc, id| place_block(doc, id, Some(&prompt_id)))
        .await
    {
        Ok(_) => state.service.end_turn(&prompt_id),
        Err(e) => {
            // The answer is lost even though generation succeeded; peers
            // learn it exactly like an abort (no response row exists).
            tracing::error!(target: "volhv", prompt_id = %prompt_id, error = %e, "response commit failed");
            state.service.end_turn(&prompt_id);
            state.service.broadcast_turn_failure(&prompt_id);
        }
    }
}

/// Placement opinions (design: Loro holds order + attachment, never text):
/// the block id is appended to the trunk order, and its prompt parent — if
/// any — is recorded for attachment. Root prompts get no parent entry.
fn place_block(
    doc: &loro::LoroDoc,
    id: &BlockId,
    parent_id: Option<&str>,
) -> Result<(), loro::LoroError> {
    doc.get_movable_list("order").push(id.to_string())?;
    if let Some(parent) = parent_id {
        doc.get_map("parents").insert(&id.to_string(), parent)?;
    }
    Ok(())
}

// ------------------------------------------------------------ GET /blocks

/// Exact-bytes guarantee (design D6): the stored JSON text is embedded via
/// `RawValue`, so re-serialization cannot reorder keys or renormalize
/// numbers — retrieved payload == appended payload.
struct BlockJson {
    id: String,
    parent: Option<String>,
    kind: &'static str,
    payload: Box<JsonRaw>,
    provenance: Option<Box<JsonRaw>>,
    created: i64,
}

impl serde::Serialize for BlockJson {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut out = s.serialize_struct("block", 6)?;
        out.serialize_field("id", &self.id)?;
        out.serialize_field("parent", &self.parent)?;
        out.serialize_field("kind", &self.kind)?;
        out.serialize_field("payload", &*self.payload)?;
        // The provenance envelope rides its stored bytes verbatim too;
        // unset reads back as JSON null (llm-turn D4: the read surface
        // gains the field, the byte-exact guarantee extends to it).
        out.serialize_field("provenance", &self.provenance)?;
        out.serialize_field("created", &self.created)?;
        out.end()
    }
}

fn block_json(block: &Block) -> Result<BlockJson, StoreError> {
    Ok(BlockJson {
        id: block.id.to_string(),
        parent: block.parent_id.as_ref().map(|p| p.to_string()),
        kind: block.kind.as_str(),
        payload: JsonRaw::from_string(block.payload.clone())
            .map_err(|e| StoreError::MalformedPayload(e.to_string()))?,
        provenance: block
            .provenance
            .as_ref()
            .map(|text| {
                JsonRaw::from_string(text.clone())
                    .map_err(|e| StoreError::MalformedProvenance(e.to_string()))
            })
            .transpose()?,
        created: block.created,
    })
}

async fn get_blocks(State(state): State<Arc<AppState>>) -> Response {
    let blocks = match state.store.history().await {
        Ok(blocks) => blocks,
        Err(e) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let out: Vec<BlockJson> = match blocks
        .iter()
        .map(block_json)
        .collect::<Result<Vec<_>, StoreError>>()
    {
        Ok(out) => out,
        Err(e) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    Json(out).into_response()
}

// ------------------------------------------------------ GET /debug/context

/// The context preview (sessions change D7): run the SAME assembler a real
/// turn at `parent` runs, and answer with the messages it would send minus
/// the request-build marker — plus the truncation counts that tell the
/// caller whether to prefix it. Read-only by construction: the assembler
/// is a pure store walk; no doc, no provider, no slot.
#[derive(Deserialize)]
struct ContextQuery {
    parent: Option<String>,
}

async fn debug_context(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ContextQuery>,
) -> Response {
    let Some(parent) = q.parent.filter(|p| !p.is_empty()) else {
        return api_error(StatusCode::NOT_FOUND, "unknown block id");
    };
    let assembly = match context::assemble(&state.store, &parent).await {
        Ok(a) => a,
        // An unknown id is the prompt-absent case (the walk found no row);
        // every other refusal is an opaque 500 — chain pathology is not
        // this endpoint's job to explain to a browser.
        Err(context::ContextError::PromptAbsent(_)) => {
            return api_error(StatusCode::NOT_FOUND, "unknown block id");
        }
        Err(e) => {
            tracing::warn!(target: "volhv", parent = %parent, error = %e,
                "context preview assembly failed");
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "context assembly failed");
        }
    };
    let dropped = assembly.dropped;
    // ChatMessage's own Serialize keeps the contractual role-first order.
    let messages = serde_json::to_value(&assembly.messages)
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()));
    let Ok(messages) = messages else {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "context serialization failed",
        );
    };
    Json(serde_json::json!({
        "parent": parent,
        "truncated": { "applied": dropped.is_some(), "dropped": dropped },
        "messages": messages,
    }))
    .into_response()
}

async fn get_block(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    // Ids are ULID text; the lookup is keyed by it directly, so any other
    // string simply finds no row -> 404 (spec: bogus id is "unknown block").
    match state.store.get(&id).await {
        Ok(Some(block)) => match block_json(&block) {
            Ok(json) => Json(json).into_response(),
            Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
        },
        Ok(None) => api_error(StatusCode::NOT_FOUND, "unknown block id"),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

// ---------------------------------------------------------------- helpers

/// The D4 provenance envelope (llm-turn): what produced a response block,
/// recorded only for response blocks. Order is contractual — a struct,
/// not a json! map. Absent provider facts serialize null, never guessed.
#[derive(serde::Serialize)]
struct Provenance<'a> {
    model: &'a str,
    url: &'a str,
    usage: Option<Usage>,
    timing: TimingMs,
    finish_reason: Option<String>,
}

#[derive(serde::Serialize)]
struct TimingMs {
    ttft_ms: Option<u64>,
    total_ms: u64,
}

/// The D6 `{"text": …}` envelope, constructed by serde so escaping is
/// exactly the JSON that GET will hand back.
fn json_text(text: &str) -> String {
    serde_json::json!({ "text": text }).to_string()
}

fn api_error(status: StatusCode, reason: &str) -> Response {
    (status, Json(serde_json::json!({ "error": reason }))).into_response()
}

fn map_commit_error(e: StoreError) -> Response {
    match e {
        StoreError::MalformedPayload(m) => api_error(StatusCode::BAD_REQUEST, &m),
        other => {
            tracing::error!(target: "volhv", error = %other, "prompt commit failed");
            api_error(StatusCode::INTERNAL_SERVER_ERROR, &other.to_string())
        }
    }
}
