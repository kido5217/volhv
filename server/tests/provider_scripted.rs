//! Scripted provider unit tests (walking-skeleton design D4; llm-turn
//! design D3): chunk order, inclusive abort — the Err arrives and nothing
//! follows it, the terminal `Done` included — and a clean stream ending in
//! a `Done` (synthetic meta: usage absent, finish reason "stop"). The same
//! source compiles as `lifecycle.rs` (see that file's note).

use futures_util::StreamExt;
use server::provider::{
    ChatMessage, ChatRole, CompletionMeta, Provider, ProviderError, ProviderEvent, ScriptedProvider,
};

fn user(text: &str) -> ChatMessage {
    ChatMessage {
        role: ChatRole::User,
        content: text.to_string(),
    }
}

async fn collect(p: &ScriptedProvider) -> Vec<Result<ProviderEvent, ProviderError>> {
    p.generate(&[user("ignored")]).collect().await
}

fn deltas(items: &[Result<ProviderEvent, ProviderError>]) -> Vec<String> {
    items
        .iter()
        .filter_map(|r| match r.as_ref().ok() {
            Some(ProviderEvent::Delta(t)) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn records_the_last_request() {
    // context-turns 1.3: replay stays byte-compatible (every test here),
    // and the provider additionally records what it was asked for —
    // byte-equal messages, in order; nothing before the first call.
    let p = ScriptedProvider::new("x");
    assert!(p.last_messages().is_none(), "no call, no record");
    let messages = [
        user("a"),
        ChatMessage {
            role: ChatRole::Assistant,
            content: "b".to_string(),
        },
    ];
    let _items: Vec<Result<ProviderEvent, ProviderError>> = p.generate(&messages).collect().await;
    assert_eq!(p.last_messages().unwrap(), messages.to_vec());
}

#[tokio::test]
async fn replays_chunks_in_order_then_done() {
    let p = ScriptedProvider::new("abcdefghijkl");
    let items = collect(&p).await;
    assert_eq!(
        deltas(&items),
        vec!["abcd".to_string(), "efgh".to_string(), "ijkl".to_string()]
    );
    assert_eq!(
        items.last(),
        Some(&Ok(ProviderEvent::Done(CompletionMeta {
            usage: None,
            finish_reason: Some("stop".to_string()),
        }))),
        "a clean scripted stream ends with its terminal Done"
    );
}

#[tokio::test]
async fn non_ascii_text_is_chunked_on_char_boundaries() {
    let p = ScriptedProvider::new("héllo wörld").chunk_size(5);
    let rejoined: String = deltas(&collect(&p).await).concat();
    assert_eq!(rejoined, "héllo wörld");
}

#[tokio::test]
async fn abort_at_ends_stream_inclusively_with_no_done() {
    let p = ScriptedProvider::new("abcdefghijkl").abort_at(2);
    let items = collect(&p).await;
    assert_eq!(
        items,
        vec![
            Ok(ProviderEvent::Delta("abcd".into())),
            Ok(ProviderEvent::Delta("efgh".into())),
            Err(ProviderError::Aborted),
        ],
        "chunks after the abort point — the Done included — are never emitted"
    );
}

#[tokio::test]
async fn abort_at_zero_fails_before_any_delta() {
    let p = ScriptedProvider::new("abc").chunk_size(2).abort_at(0);
    let items = collect(&p).await;
    assert_eq!(items, vec![Err(ProviderError::Aborted)]);
}

#[tokio::test]
async fn abort_at_past_the_end_completes_normally() {
    let p = ScriptedProvider::new("abc").chunk_size(2).abort_at(99);
    let items = collect(&p).await;
    assert_eq!(deltas(&items), vec!["ab", "c"]);
    assert!(matches!(items.last(), Some(Ok(ProviderEvent::Done(_)))));
}

#[tokio::test]
async fn scripted_provider_answers_accessors_with_synthetic_identity() {
    // Test-only identity (D3 carrier ruling): fixed constants, ready true.
    let p = ScriptedProvider::new("x");
    assert_eq!(p.model(), "scripted");
    assert_eq!(p.endpoint(), "scripted://test");
    assert!(p.ready());
}
