//! Turn providers (walking-skeleton design D4; llm-turn design D3).
//!
//! The provider seam is an EVENT stream: text deltas, then one terminal
//! `Done` carrying what the provider reported about the completion. The
//! turn task accumulates, owns the timing clock, and treats every `Err`
//! identically (no response commits); nothing else in the server may know
//! what "the provider" is. The envelope's identity fields (`model`/`url`)
//! and the key-presence readiness signal ride trait accessors: the provider
//! knows what it was built from, `AppState` stays settings-free (D3 carrier
//! ruling).

use futures_util::stream::{self, Stream, StreamExt};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A provider failure mid-stream. The distinction matters only for logs;
/// the turn lifecycle treats every error identically (no response commits).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    /// The scripted provider's abort-at-N knob fired (stands in for any
    /// mid-stream transport/model failure).
    Aborted,
    Other(String),
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Aborted => write!(f, "provider stream aborted"),
            Self::Other(s) => write!(f, "provider error: {s}"),
        }
    }
}

impl std::error::Error for ProviderError {}

/// Token counts as the provider REPORTED them. Absent usage is `None` at
/// the `CompletionMeta` level — never guessed (llm-turn spec). The field
/// names are the envelope's wire names (llm-turn D4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
}

/// What a completing stream carries: the provider's reported usage and
/// finish reason, each `None` when the provider never sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionMeta {
    pub usage: Option<Usage>,
    pub finish_reason: Option<String>,
}

/// One stream event. `Delta` chunks arrive exactly once, in order; `Done`
/// is terminal and arrives after the last delta. A stream that ends with
/// neither `Done` nor `Err` is a transport failure — providers surface the
/// `Err`, never a silent happy end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderEvent {
    Delta(String),
    Done(CompletionMeta),
}

pub type ProviderStream<'a> =
    Pin<Box<dyn Stream<Item = Result<ProviderEvent, ProviderError>> + Send + 'a>>;

/// The dialect-neutral role of an assembled message (context-turns D2).
/// The assembly layer speaks these names; each provider maps them to its
/// own wire dialect (`user`/`assistant`/`system` is what the configured
/// chat-completions endpoint expects; a native-Anthropic impl maps the
/// same enum inside itself).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    User,
    Assistant,
    System,
}

/// One message of a provider request. Field order is contractual: serde
/// serializes struct fields in declaration order, so a `Vec<ChatMessage>`
/// renders role-first (`{"role":…,"content":…}`) — a `json!` map would
/// alphabetize every object to content-first (the app.rs provenance note
/// is the same hazard).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

pub trait Provider: Send + Sync {
    /// Generate against the turn's assembled context, in request order
    /// (root-first, ending with this turn's prompt — context-turns D1).
    fn generate(&self, messages: &[ChatMessage]) -> ProviderStream<'_>;

    /// The model identity to record in provenance — what this provider was
    /// built from, not what a settings struct once said.
    fn model(&self) -> &str;

    /// The endpoint identity to record in provenance.
    fn endpoint(&self) -> &str;

    /// Whether a completion request is possible at all (key presence).
    /// `false` means `POST /turn` refuses before committing (D5); it is a
    /// cheap readiness answer, never a request.
    fn ready(&self) -> bool;
}

/// Canned-response provider (tests + examples): `text` replayed in
/// `chunk_size`-char pieces, `delay` between them, optional abort at chunk
/// index `abort_at` (that chunk yields `Err`, nothing after it — including
/// the `Done`). A clean run ends with a synthetic `Done`: usage absent (the
/// scripted stream reports no counts) and finish reason `"stop"`.
pub struct ScriptedProvider {
    text: String,
    chunk_size: usize,
    delay: Duration,
    abort_at: Option<usize>,
    /// The last request handed to `generate` (context-turns D6): contract
    /// tests assert the assembled context through the scripted lane while
    /// replay stays byte-compatible. Recorded at CALL time — a turn whose
    /// provider is never called leaves it `None`.
    last_request: Mutex<Option<Vec<ChatMessage>>>,
}

impl ScriptedProvider {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            chunk_size: 4,
            delay: Duration::ZERO,
            abort_at: None,
            last_request: Mutex::new(None),
        }
    }

    pub fn chunk_size(mut self, n: usize) -> Self {
        self.chunk_size = n.max(1);
        self
    }

    pub fn delay(mut self, d: Duration) -> Self {
        self.delay = d;
        self
    }

    pub fn abort_at(mut self, chunk_index: usize) -> Self {
        self.abort_at = Some(chunk_index);
        self
    }

    /// The messages of the most recent `generate` call, if any.
    pub fn last_messages(&self) -> Option<Vec<ChatMessage>> {
        self.last_request
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Provider for ScriptedProvider {
    fn generate(&self, messages: &[ChatMessage]) -> ProviderStream<'_> {
        *self.last_request.lock().unwrap_or_else(|e| e.into_inner()) = Some(messages.to_vec());
        // Character-safe chunking: response text may be non-ASCII.
        let chars: Vec<char> = self.text.chars().collect();
        let mut items: Vec<Result<ProviderEvent, ProviderError>> = chars
            .chunks(self.chunk_size)
            .enumerate()
            .map(|(i, c)| {
                if self.abort_at.is_some_and(|n| n == i) {
                    Err(ProviderError::Aborted)
                } else {
                    Ok(ProviderEvent::Delta(c.iter().collect()))
                }
            })
            .collect();
        // The terminal event rides the same sequence: the scan below drops
        // everything from the first Err onward, so an aborted stream never
        // emits its Done.
        items.push(Ok(ProviderEvent::Done(CompletionMeta {
            usage: None,
            finish_reason: Some("stop".to_string()),
        })));
        let delay = self.delay;
        stream::iter(items.into_iter().map(move |item| {
            let delay = delay;
            async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                item
            }
        }))
        // Each item is a sleep-then-emit future; buffered(1) polls them one
        // at a time, preserving order and the delay between chunks.
        .buffered(1)
        // The error terminates the stream INCLUSIVELY — the turn task must
        // SEE the Err (it is the failure signal) — and events after the
        // abort point (including Done) must never reach it (spec: no
        // growth after failure). (futures-util's take_while would DROP the
        // failing item.)
        .scan(false, |failed, item| {
            let keep = if *failed {
                None
            } else {
                if item.is_err() {
                    *failed = true;
                }
                Some(item)
            };
            std::future::ready(keep)
        })
        .boxed()
    }

    // A scripted provider is test-only content (D3 carrier ruling): it
    // answers ready with a fixed synthetic identity.
    fn model(&self) -> &str {
        "scripted"
    }

    fn endpoint(&self) -> &str {
        "scripted://test"
    }

    fn ready(&self) -> bool {
        true
    }
}

/// Convenience for wiring AppState.
pub type SharedProvider = Arc<dyn Provider>;

// ---------------------------------------------------------------- HTTP provider
//
// OpenAI-compatible Chat Completions over streaming SSE (llm-turn design
// D3/D5). The stream is driven by an explicit state machine: attempts,
// budgets and terminal events are the spec's, encoded literally.

use crate::settings::LlmSettings;
use bytes::Bytes;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::time::{Instant, timeout, timeout_at};

/// Pre-request connect budget (D3: 10 s). Beyond it the attempt failed.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Retries after the initial attempt for retryable pre-stream failures.
pub const PRE_STREAM_MAX_RETRIES: usize = 3;
/// A Retry-After beyond this (D3: 30 s) is truncated, not obeyed blindly.
pub const RETRY_AFTER_CAP: Duration = Duration::from_secs(30);
/// Terminal budget from attempt start to first parsed stream event.
pub const FIRST_TOKEN_BUDGET: Duration = Duration::from_secs(60);
/// Terminal budget between consecutive parsed stream events once the
/// stream has produced one (keepalive comments count as events).
pub const IDLE_BUDGET: Duration = Duration::from_secs(120);
/// Base for the exponential backoff of retryable failures that carry no
/// Retry-After (transport errors, plain 5xx/408): 500 ms, 1 s, 2 s.
pub const BACKOFF_BASE: Duration = Duration::from_millis(500);

/// Wire budgets, all overridable on the builder so tests prove the policy
// (including the 30 s cap) without waiting on production timeouts.
#[derive(Debug, Clone, Copy)]
struct Budgets {
    first_token: Duration,
    idle: Duration,
    max_retries: usize,
    retry_after_cap: Duration,
    backoff_base: Duration,
}

pub struct HttpProvider {
    /// Settings url verbatim — what the provenance envelope records.
    url_base: String,
    /// `{url_base}/chat/completions` — what gets POSTed to.
    url_full: String,
    model_id: String,
    key: Option<String>,
    connect: Duration,
    client: reqwest::Client,
    budgets: Budgets,
}

impl HttpProvider {
    /// Build from plain parts (what a resolved-settings caller has after
    /// exposing the key; tests name the url/model/key directly).
    pub fn new(
        url_base: impl Into<String>,
        model_id: impl Into<String>,
        key: Option<String>,
    ) -> Self {
        Self::build(
            url_base.into(),
            model_id.into(),
            key,
            CONNECT_TIMEOUT,
            Budgets {
                first_token: FIRST_TOKEN_BUDGET,
                idle: IDLE_BUDGET,
                max_retries: PRE_STREAM_MAX_RETRIES,
                retry_after_cap: RETRY_AFTER_CAP,
                backoff_base: BACKOFF_BASE,
            },
        )
    }

    /// Build from RESOLVED settings; the key (when set) is exposed to the
    /// request builder only — it never reaches logs or provenance.
    pub fn from_settings(llm: &LlmSettings) -> Self {
        Self::new(
            llm.url.clone(),
            llm.model_id.clone(),
            llm.key.as_ref().map(|k| k.expose().to_string()),
        )
    }

    fn build(
        url_base: String,
        model_id: String,
        key: Option<String>,
        connect: Duration,
        budgets: Budgets,
    ) -> Self {
        let url_full = format!("{}/chat/completions", url_base.trim_end_matches('/'));
        Self {
            url_base,
            url_full,
            model_id,
            key,
            connect,
            client: Self::client_for(connect),
            budgets,
        }
    }

    /// The one place the HTTP client is built, so every setter that
    /// touches connect keeps the same construction.
    fn client_for(connect: Duration) -> reqwest::Client {
        reqwest::Client::builder()
            .connect_timeout(connect)
            .build()
            .expect("static client build")
    }

    pub fn with_first_token_budget(mut self, d: Duration) -> Self {
        self.budgets.first_token = d;
        self
    }

    pub fn with_idle_budget(mut self, d: Duration) -> Self {
        self.budgets.idle = d;
        self
    }

    pub fn with_max_retries(mut self, n: usize) -> Self {
        self.budgets.max_retries = n;
        self
    }

    pub fn with_retry_after_cap(mut self, d: Duration) -> Self {
        self.budgets.retry_after_cap = d;
        self
    }

    pub fn with_backoff_base(mut self, d: Duration) -> Self {
        self.budgets.backoff_base = d;
        self
    }

    pub fn with_connect_timeout(mut self, d: Duration) -> Self {
        self.connect = d;
        self.client = Self::client_for(d);
        self
    }
}

/// The chat-completions request body (context-turns D2): a struct, not a
/// json! map — serde struct order IS wire order, so the `messages` array
/// elements come out role-first exactly as `ChatMessage` declares them
/// (a `json!` map would alphabetize every object content-first; the
/// app.rs provenance envelope note is the same hazard).
#[derive(serde::Serialize)]
struct RequestBody<'a> {
    model: &'a str,
    messages: &'a [ChatMessage],
    stream: bool,
    stream_options: StreamOptions,
}

#[derive(serde::Serialize)]
struct StreamOptions {
    include_usage: bool,
}

impl Provider for HttpProvider {
    fn generate(&self, messages: &[ChatMessage]) -> ProviderStream<'_> {
        let Some(key) = &self.key else {
            // D5: a missing key is named and nothing else — no url, no
            // model, no value to leak.
            return stream::once(async {
                Err(ProviderError::Other(
                    "llm.key: no API key configured".to_string(),
                ))
            })
            .boxed();
        };
        let body = serde_json::to_string(&RequestBody {
            model: &self.model_id,
            messages,
            stream: true,
            stream_options: StreamOptions {
                include_usage: true,
            },
        })
        .expect("infallible");
        let machine = Machine {
            client: &self.client,
            url: &self.url_full,
            key: key.clone(),
            body,
            budgets: self.budgets,
            attempts: 0,
            phase: Phase::Send,
        };
        stream::unfold(machine, |m| async move { m.step().await }).boxed()
    }

    fn model(&self) -> &str {
        &self.model_id
    }

    fn endpoint(&self) -> &str {
        &self.url_base
    }

    fn ready(&self) -> bool {
        self.key.is_some()
    }
}

/// Cap on the one-line echo of a payload in an error message: the size
/// bounds cap the stream, the preview caps the log line.
fn preview(s: &str) -> String {
    let mut out: String = s.chars().take(200).collect();
    if out.len() < s.len() {
        out.push('…');
    }
    out
}

/// The stream's whole state between polls: the machine IS the seam.
enum Phase {
    /// Issue the next attempt (request built and sent inside `step`).
    Send,
    /// Reading SSE; everything about the attempt lives in `Sse`.
    Stream(Sse),
    /// A queued terminal Err from a pre-stream failure (emitted once).
    Failed(Option<ProviderError>),
    /// Terminal: every later poll yields None.
    Done,
}

/// Ceilings on hostile or broken upstream bytes. The idle clock fires
/// only between DISPATCHED events, so a stream of data without newlines
/// (the line buffer) or of `data:` lines without a blank delimiter (the
/// event accumulator) grows memory unbounded inside one budget. Real
/// `data:` lines are kilobytes and one chunk is one event; these caps
/// bound memory, never the protocol.
const MAX_LINE_BYTES: usize = 1 << 20; // unterminated single line
const MAX_EVENT_BYTES: usize = 4 << 20; // accumulated data lines of one event
/// What one `data:` line costs the event bound beyond its payload: the
/// Vec slot and String heap the entry occupies whether or not it is
/// empty (payload-only counting let empty lines bypass the bound).
const DATA_LINE_OVERHEAD: usize = 32;

/// Per-attempt SSE reader state: byte buffer, event accumulator, parsed
/// meta, and the queue of events ready to yield.
struct Sse {
    body: futures_util::stream::BoxStream<'static, Result<Bytes, reqwest::Error>>,
    buf: Vec<u8>,
    /// Data lines of the event currently being accumulated.
    data: Vec<String>,
    /// Total bytes in `data` (the event-size bound, O(1) per line).
    data_bytes: usize,
    queue: VecDeque<Result<ProviderEvent, ProviderError>>,
    /// A terminal event is in `queue` (or `queue` was the terminal): stop
    /// reading the body; drain and end.
    terminal: bool,
    usage: Option<Usage>,
    finish: Option<String>,
    /// First-token vs idle budget selection.
    awaiting_first: bool,
    /// Rolling idle clock: re-armed by every parsed event (D6).
    deadline: Instant,
    /// Hard first-token deadline: the attempt's send + `first_token`
    /// (D6: the watchdog starts when the request is sent). Discharged
    /// only by a text delta, never by a keepalive — while armed it binds
    /// alongside the idle clock.
    first_deadline: Instant,
    idle_budget: Duration,
}

struct Machine<'a> {
    client: &'a reqwest::Client,
    url: &'a str,
    key: String,
    body: String,
    budgets: Budgets,
    /// Attempts issued so far (the failed one is already counted).
    attempts: usize,
    phase: Phase,
}

impl Sse {
    /// One terminal Err for a size-bound breach; the terminal flag keeps
    /// it the ONLY queued error (the machine ends at the first terminal).
    fn fail_size(&mut self, what: &str, max: usize) {
        self.terminal = true;
        self.queue.push_back(Err(ProviderError::Other(format!(
            "provider stream {what} exceeded the {max}-byte bound"
        ))));
    }

    fn feed(&mut self, bytes: Bytes) {
        self.buf.extend_from_slice(&bytes);
        let mut start = 0usize;
        while let Some(rel) = self.buf[start..].iter().position(|&b| b == b'\n') {
            // A COMPLETED oversized line must fail here too: the
            // post-loop check only sees the unterminated tail, and a
            // huge comment/unknown line is consumed and dropped with
            // no other accumulator to catch it (CodeRabbit round 2).
            if !self.terminal && rel > MAX_LINE_BYTES {
                self.buf.clear();
                self.fail_size("line", MAX_LINE_BYTES);
                return;
            }
            let end = start + rel;
            let mut line = String::from_utf8_lossy(&self.buf[start..end]).into_owned();
            if line.ends_with('\r') {
                line.pop();
            }
            start = end + 1;
            self.consume_line(&line);
            if self.terminal {
                // A breach (or [DONE]) mid-chunk: stop parsing the rest
                // of the read; every later line would only append to a
                // dead accumulator (CodeRabbit round 3).
                self.buf.clear();
                return;
            }
        }
        self.buf.drain(..start);
        if !self.terminal && self.buf.len() > MAX_LINE_BYTES {
            self.fail_size("line", MAX_LINE_BYTES);
        }
        // A partial event is NOT an event: the first-token/idle clocks keep
        // running unless `consume_line` dispatched one (which refreshes via
        // `dispatch`).
    }

    fn consume_line(&mut self, line: &str) {
        if line.is_empty() {
            self.dispatch();
        } else if let Some(field) = line.strip_prefix(':') {
            let _ = field; // comment (keepalive): reaches the peer as an event at dispatch
            if !self.data.is_empty() {
                return; // comment inside an open event: no effect
            }
            self.dispatch(); // standalone keepalive: an event with no data
        } else if let Some(payload) = line.strip_prefix("data:") {
            if self.terminal {
                return; // stream over: the accumulator is dead, feed nothing into it
            }
            let piece = payload.strip_prefix(' ').unwrap_or(payload);
            {
                // Charge per-line overhead, not just payload bytes:
                // empty `data:` lines would otherwise add Vec entries
                // (memory) against a counter that never moves.
                self.data_bytes += piece.len() + DATA_LINE_OVERHEAD;
                if self.data_bytes > MAX_EVENT_BYTES {
                    self.data.clear();
                    self.fail_size("event", MAX_EVENT_BYTES);
                    return;
                }
            }
            self.data.push(piece.to_string());
        }
        // Other SSE fields (event:, id:, retry:) carry nothing for us.
    }

    fn dispatch(&mut self) {
        let data = std::mem::take(&mut self.data);
        self.data_bytes = 0;
        // Every parsed event — a keepalive comment included — refreshes
        // the idle clock, but only a TEXT DELTA discharges the first-token
        // wait (D6): a ping-only stream must not hold the turn open past
        // the first-token budget.
        self.deadline = Instant::now() + self.idle_budget;
        if self.terminal {
            return; // bytes after [DONE] are noise
        }
        if data.is_empty() {
            return; // keepalive-only event
        }
        let payload = data.join("\n");
        let payload = payload.trim();
        if payload == "[DONE]" {
            self.queue.push_back(Ok(ProviderEvent::Done(CompletionMeta {
                usage: self.usage.take(),
                finish_reason: self.finish.take(),
            })));
            self.terminal = true;
            return;
        }
        let Ok(chunk) = serde_json::from_str::<Chunk>(payload) else {
            // D3's tolerance is about FIELDS (unknown ones ignored,
            // optionals null): a non-empty data payload that is neither
            // [DONE] nor a decodable chunk — including an error payload
            // shaped `{"error":..,"choices":null}` — comes from a broken
            // upstream. Silently dropping it and letting a later [DONE]
            // complete would COMMIT TRUNCATED TEXT (CodeRabbit #11), so
            // it is terminal.
            self.queue.push_back(Err(ProviderError::Other(format!(
                "provider sent an undecodable data payload: {}",
                preview(payload)
            ))));
            self.terminal = true;
            return;
        };
        if chunk.error.is_some() {
            self.queue.push_back(Err(ProviderError::Other(format!(
                "provider stream error: {}",
                preview(payload)
            ))));
            self.terminal = true;
            return;
        }
        for choice in chunk.choices {
            if let Some(text) = choice.delta.and_then(|d| d.content)
                && !text.is_empty()
            {
                // The first real token: the hard first-token wait ends;
                // from here only the rolling idle clock binds.
                self.awaiting_first = false;
                self.queue.push_back(Ok(ProviderEvent::Delta(text)));
            }
            if choice.finish_reason.is_some() {
                self.finish = choice.finish_reason;
            }
        }
        if let Some(u) = chunk.usage {
            // Both counts or nothing: a half-reported pair is never guessed.
            if let (Some(input), Some(output)) = (u.input(), u.output()) {
                self.usage = Some(Usage { input, output });
            }
        }
    }
}

/// Tolerant wire shapes (D3): unknown fields ignored, nullable fields
/// default to None. `prompt_tokens`/`completion_tokens` are the OpenAI
/// spellings of input/output; renamed here so the rest of the server
/// never speaks provider dialect.
#[derive(serde::Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<ChunkChoice>,
    usage: Option<ChunkUsage>,
    #[serde(default)]
    error: Option<serde_json::Value>,
}

#[derive(serde::Deserialize)]
struct ChunkChoice {
    delta: Option<ChunkDelta>,
    finish_reason: Option<String>,
}

#[derive(serde::Deserialize)]
struct ChunkDelta {
    content: Option<String>,
}

#[derive(serde::Deserialize)]
struct ChunkUsage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
}

impl ChunkUsage {
    fn input(&self) -> Option<u64> {
        self.prompt_tokens
    }
    fn output(&self) -> Option<u64> {
        self.completion_tokens
    }
}

impl<'a> Machine<'a> {
    async fn step(mut self) -> Option<(Result<ProviderEvent, ProviderError>, Self)> {
        loop {
            match std::mem::replace(&mut self.phase, Phase::Done) {
                Phase::Done => {
                    self.phase = Phase::Done;
                    return None;
                }
                Phase::Failed(err) => {
                    if let Some(e) = err {
                        return Some((Err(e), self));
                    }
                    self.phase = Phase::Done;
                    return None;
                }
                Phase::Send => {
                    self.attempts += 1;
                    // D6: the per-attempt first-token watchdog starts when
                    // the request is SENT — a server that accepts the
                    // connection but never answers at all is a budget
                    // breach, not an infinite wait (a breach is not a
                    // retryable status: broken, not busy).
                    let attempt_start = Instant::now();
                    let sent = timeout(
                        self.budgets.first_token,
                        self.client
                            .post(self.url)
                            .bearer_auth(&self.key)
                            .header(reqwest::header::CONTENT_TYPE, "application/json")
                            .body(self.body.clone())
                            .send(),
                    )
                    .await;
                    match sent {
                        Err(_elapsed) => {
                            self.phase = Phase::Failed(Some(ProviderError::Other(
                                "provider did not respond within the first-token budget"
                                    .to_string(),
                            )));
                        }
                        Ok(Err(e)) => {
                            // Transport/connect failure: an attempt that
                            // failed, retried under the same policy.
                            match self.plan_retry(None) {
                                Some(wait) => {
                                    tokio::time::sleep(wait).await;
                                    self.phase = Phase::Send;
                                }
                                None => {
                                    self.phase =
                                        Phase::Failed(Some(ProviderError::Other(format!(
                                            "provider unreachable after {} attempts: {e}",
                                            self.attempts
                                        ))));
                                }
                            }
                        }
                        Ok(Ok(resp)) => {
                            let status = resp.status();
                            if status.is_success() {
                                let now = Instant::now();
                                self.phase = Phase::Stream(Sse {
                                    body: resp.bytes_stream().boxed(),
                                    buf: Vec::new(),
                                    data: Vec::new(),
                                    data_bytes: 0,
                                    queue: VecDeque::new(),
                                    terminal: false,
                                    usage: None,
                                    finish: None,
                                    awaiting_first: true,
                                    deadline: now + self.budgets.idle,
                                    // Measured from the send, not the
                                    // response head: header wait is charged.
                                    first_deadline: attempt_start + self.budgets.first_token,
                                    idle_budget: self.budgets.idle,
                                });
                            } else if is_retryable(status) {
                                let wait_after = retry_after(resp.headers());
                                match self.plan_retry(wait_after) {
                                    Some(wait) => {
                                        tokio::time::sleep(wait).await;
                                        self.phase = Phase::Send;
                                    }
                                    None => {
                                        self.phase =
                                            Phase::Failed(Some(ProviderError::Other(format!(
                                                "provider returned {status} after {} attempts",
                                                self.attempts
                                            ))));
                                    }
                                }
                            } else {
                                // Other non-2xx (4xx incl. auth failures):
                                // the attempt failed for good; the reason
                                // carries the provider's status.
                                self.phase = Phase::Failed(Some(ProviderError::Other(format!(
                                    "provider returned {status}"
                                ))));
                            }
                        }
                    }
                }
                Phase::Stream(mut sse) => {
                    if let Some(item) = sse.queue.pop_front() {
                        if sse.queue.is_empty() && sse.terminal {
                            // Terminal item delivered; the body is dropped
                            // (connection closed) at the next poll.
                            self.phase = Phase::Done;
                        } else {
                            self.phase = Phase::Stream(sse);
                        }
                        return Some((item, self));
                    }
                    if sse.terminal {
                        self.phase = Phase::Done;
                        continue;
                    }
                    // While the first-token wait is armed both clocks bind:
                    // whichever deadline lands first kills the attempt.
                    let active = if sse.awaiting_first {
                        sse.deadline.min(sse.first_deadline)
                    } else {
                        sse.deadline
                    };
                    match timeout_at(active, sse.body.next()).await {
                        Err(_elapsed) => {
                            let budget =
                                if sse.awaiting_first && Instant::now() >= sse.first_deadline {
                                    "first-token budget"
                                } else {
                                    "idle budget"
                                };
                            self.phase = Phase::Failed(Some(ProviderError::Other(format!(
                                "provider stream exceeded the {budget}"
                            ))));
                        }
                        Ok(None) => {
                            // EOF without [DONE]: never a happy end (D3).
                            self.phase = Phase::Failed(Some(ProviderError::Other(
                                "provider stream closed before completion".to_string(),
                            )));
                        }
                        Ok(Some(Err(e))) => {
                            // Mid-body transport failure: deltas already
                            // fanned out are never re-requested; fail.
                            self.phase = Phase::Failed(Some(ProviderError::Other(format!(
                                "provider stream dropped: {e}"
                            ))));
                        }
                        Ok(Some(Ok(bytes))) => {
                            sse.feed(bytes);
                            self.phase = Phase::Stream(sse);
                        }
                    }
                }
            }
        }
    }

    /// A retryable attempt just failed (`attempts` already counts it).
    /// Returns the wait before the next attempt, or None when the policy
    /// says this is the terminal failure. Retry-After is obeyed exactly,
    /// capped; otherwise exponential backoff with a small additive jitter
    /// (never below the pure-backoff floor).
    fn plan_retry(&self, retry_after: Option<Duration>) -> Option<Duration> {
        if self.attempts > self.budgets.max_retries {
            return None;
        }
        let wait = match retry_after {
            Some(ra) => ra.min(self.budgets.retry_after_cap),
            None => {
                let base = self.budgets.backoff_base.saturating_mul(
                    1u32.checked_shl((self.attempts - 1).min(16) as u32)
                        .unwrap_or(u32::MAX),
                );
                // Cheap deterministic jitter source: the clock.
                let nanos = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.subsec_nanos())
                    .unwrap_or(0);
                base + base.mul_f64(f64::from(nanos % 1000) / 5000.0) // 0–20% of base
            }
        };
        Some(wait)
    }
}

fn is_retryable(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429) || status.is_server_error()
}

/// Retry-After in seconds form only (an HTTP-date is treated as absent:
/// providers under test signal seconds, and a bogus date must not become
/// a hang).
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_message_wire_shape_is_role_first_with_lowercase_roles() {
        // D2's wire names, pinned — the provider_http and e2e assertions
        // key off them. Struct order is declaration order: role first.
        for (role, name) in [
            (ChatRole::User, "user"),
            (ChatRole::Assistant, "assistant"),
            (ChatRole::System, "system"),
        ] {
            let message = ChatMessage {
                role,
                content: "x".to_string(),
            };
            assert_eq!(
                serde_json::to_string(&message).unwrap(),
                format!(r#"{{"role":"{name}","content":"x"}}"#)
            );
        }
        // The array the request embeds preserves element and field order.
        let messages = [
            ChatMessage {
                role: ChatRole::User,
                content: "a".to_string(),
            },
            ChatMessage {
                role: ChatRole::Assistant,
                content: "b".to_string(),
            },
        ];
        assert_eq!(
            serde_json::to_string(&messages).unwrap(),
            r#"[{"role":"user","content":"a"},{"role":"assistant","content":"b"}]"#
        );
    }

    fn fresh_sse() -> Sse {
        let now = Instant::now();
        Sse {
            body: futures_util::stream::empty::<Result<Bytes, reqwest::Error>>().boxed(),
            buf: Vec::new(),
            data: Vec::new(),
            data_bytes: 0,
            queue: VecDeque::new(),
            terminal: false,
            usage: None,
            finish: None,
            awaiting_first: true,
            deadline: now + Duration::from_secs(60),
            first_deadline: now + Duration::from_secs(60),
            idle_budget: Duration::from_secs(60),
        }
    }

    #[test]
    fn a_breach_midchunk_stops_the_feed_before_later_data_lines() {
        // Parser-level witness (CodeRabbit round 3): the event-bound
        // breach and 50k further data lines arrive in ONE feed call;
        // after terminal, no further line may touch the accumulator
        // and the unread tail of the chunk is discarded.
        let mut s = fresh_sse();
        let breach = "data: \n".repeat(200_000);
        let after = "data: {\"choices\":[]}\n".repeat(50_000);
        let mut chunk = breach.into_bytes();
        chunk.extend_from_slice(after.as_bytes());
        s.feed(Bytes::from(chunk));
        assert!(s.terminal);
        assert_eq!(s.queue.len(), 1, "exactly the terminal Err from the breach");
        assert!(
            s.data.is_empty(),
            "no post-terminal line entered the accumulator: {} entries",
            s.data.len()
        );
        assert_eq!(s.buf.len(), 0, "the unread tail is discarded, not parsed");
    }
}
