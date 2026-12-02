//! Scripted provider unit tests (walking-skeleton task 6.1): chunk
//! sequence, abort point, and the "nothing after the error" guarantee.

use futures_util::StreamExt;
use server::provider::{Provider, ProviderError, ScriptedProvider};

async fn collect(p: &ScriptedProvider) -> Vec<Result<String, ProviderError>> {
    p.generate("ignored").collect().await
}

#[tokio::test]
async fn chunks_replay_the_full_text_in_order() {
    let p = ScriptedProvider::new("abcdefghij").chunk_size(4);
    let chunks = collect(&p).await;
    let texts: Vec<String> = chunks.into_iter().map(|r| r.unwrap()).collect();
    assert_eq!(texts, ["abcd", "efgh", "ij"]);
    assert_eq!(texts.concat(), "abcdefghij");
}

#[tokio::test]
async fn abort_emits_error_at_the_index_and_stops() {
    let p = ScriptedProvider::new("abcdefghijklmnop")
        .chunk_size(4)
        .abort_at(2);
    let chunks = collect(&p).await;
    assert_eq!(chunks.len(), 3, "two oks, then the Err, then nothing");
    assert_eq!(chunks[0].as_deref().unwrap(), "abcd");
    assert_eq!(chunks[1].as_deref().unwrap(), "efgh");
    assert_eq!(chunks[2], Err(ProviderError::Aborted));
}

#[tokio::test]
async fn abort_at_zero_fails_immediately() {
    let p = ScriptedProvider::new("anything").abort_at(0);
    assert_eq!(collect(&p).await, vec![Err(ProviderError::Aborted)]);
}

#[tokio::test]
async fn non_ascii_text_chunks_safely() {
    let p = ScriptedProvider::new("привет").chunk_size(3);
    let chunks = collect(&p).await;
    let texts: String = chunks.into_iter().map(|r| r.unwrap()).collect();
    assert_eq!(
        texts, "привет",
        "multibyte chars must not split mid-codepoint"
    );
}
