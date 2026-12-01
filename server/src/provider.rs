//! Turn providers (walking-skeleton design D1/D6, task 6.1).
//!
//! The skeleton talks to a scripted provider only — canned text replayed in
//! chunks. The trait exists so change 3 can drop a real LLM client in
//! without touching the turn lifecycle; nothing else in the server may know
//! what "the provider" is.

use futures_util::stream::{self, Stream, StreamExt};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

/// A provider failure mid-stream. The distinction matters only for logs;
/// the turn lifecycle treats every error identically (no response commits).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    /// The scripted provider's abort-at-N knob fired (stands in for any
    /// mid-stream transport/model failure in change 3).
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

/// One chunk = the next delta of response text. Providers stream DELTAS;
/// the turn task accumulates and owns the cumulative value.
pub type ChunkStream<'a> = Pin<Box<dyn Stream<Item = Result<String, ProviderError>> + Send + 'a>>;

pub trait Provider: Send + Sync {
    fn generate(&self, prompt: &str) -> ChunkStream<'_>;
}

/// Canned-response provider (tests + skeleton demo): `text` replayed in
/// `chunk_size`-char pieces, `delay` between them, optional abort at chunk
/// index `abort_at` (that chunk yields `Err`, nothing after it).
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
    fn generate(&self, _prompt: &str) -> ChunkStream<'_> {
        // Character-safe chunking: response text may be non-ASCII.
        let chars: Vec<char> = self.text.chars().collect();
        let chunks: Vec<String> = chars
            .chunks(self.chunk_size)
            .map(|c| c.iter().collect())
            .collect();
        let delay = self.delay;
        let abort_at = self.abort_at;
        stream::iter(chunks.into_iter().enumerate().map(move |(i, chunk)| {
            let abort = abort_at.is_some_and(|n| n == i);
            async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                if abort {
                    Err(ProviderError::Aborted)
                } else {
                    Ok(chunk)
                }
            }
        }))
        // Each item is a sleep-then-emit future; buffered(1) polls them one
        // at a time, preserving order and the delay between chunks.
        .buffered(1)
        // The error terminates the stream INCLUSIVELY — the turn task must
        // SEE the Err (it is the failure signal) — and chunks after the
        // abort point must never reach it (spec: no growth after failure).
        // (futures-util's take_while would DROP the failing item.)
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
}

/// Convenience for wiring AppState.
pub type SharedProvider = Arc<dyn Provider>;
