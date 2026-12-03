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
use std::sync::Arc;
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
/// the `CompletionMeta` level — never guessed (llm-turn spec).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

pub trait Provider: Send + Sync {
    fn generate(&self, prompt: &str) -> ProviderStream<'_>;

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
}

impl ScriptedProvider {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            chunk_size: 4,
            delay: Duration::ZERO,
            abort_at: None,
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
}

impl Provider for ScriptedProvider {
    fn generate(&self, _prompt: &str) -> ProviderStream<'_> {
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
