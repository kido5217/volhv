//! Pre-stream retry policy (llm-turn task 4.1): 429 obeys Retry-After
//! (capped); 408 and 5xx retry on bounded exponential backoff; other 4xx
//! fail immediately; transport/connection failures are attempt failures
//! under the same bounds — at most 1 + 3 requests, then the turn fails.

mod common;

use common::Plan;
use futures_util::StreamExt;
use server::provider::{ChatMessage, ChatRole, HttpProvider, Provider, ProviderEvent};
use std::time::{Duration, Instant};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn delta(text: &str) -> String {
    format!(r#"{{"choices":[{{"delta":{{"content":"{text}"}}}}]}}"#)
}

fn ok_sse() -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(format!("data: {}\n\ndata: [DONE]\n\n", delta("fine")))
}

/// Fast-backoff provider for the count tests: proves the policy without
/// living through production backoff waits.
fn fast_backoff(url: &str) -> HttpProvider {
    HttpProvider::new(url, "gpt-test", Some("sk-test".to_string()))
        .with_backoff_base(Duration::from_millis(10))
}

fn user(text: &str) -> ChatMessage {
    ChatMessage {
        role: ChatRole::User,
        content: text.to_string(),
    }
}

async fn collect_err(p: &HttpProvider) -> String {
    let items: Vec<_> = p.generate(&[user("x")]).collect().await;
    assert_eq!(items.len(), 1, "retry policy is terminal Err: {items:?}");
    assert!(items[0].is_err());
    items[0].as_ref().unwrap_err().to_string()
}

#[tokio::test]
async fn rate_limit_obeys_retry_after_then_succeeds() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "1"))
        .up_to_n_times(1)
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ok_sse())
        .mount(&srv)
        .await;
    let t0 = Instant::now();
    let items = fast_backoff(&srv.uri())
        .generate(&[user("x")])
        .collect::<Vec<_>>()
        .await;
    let elapsed = t0.elapsed();
    assert!(
        matches!(items.first(), Some(Ok(ProviderEvent::Delta(_)))),
        "the retry succeeds: {items:?}"
    );
    assert_eq!(srv.received_requests().await.unwrap().len(), 2);
    assert!(
        elapsed >= Duration::from_millis(950),
        "the retry is no sooner than the server's delay: {elapsed:?}"
    );
}

#[tokio::test]
async fn absurd_retry_after_is_capped_at_the_setting_not_waited_out() {
    // Retry-After: 3600, cap lowered to 200 ms — the cap is what the test
    // waits on, proving the truncation without living through 30 s.
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "3600"))
        .mount(&srv)
        .await;
    let provider = fast_backoff(&srv.uri())
        .with_retry_after_cap(Duration::from_millis(200))
        .with_backoff_base(Duration::from_millis(10));
    let t0 = Instant::now();
    let msg = collect_err(&provider).await;
    let elapsed = t0.elapsed();
    assert!(msg.contains("429"), "{msg}");
    assert_eq!(
        srv.received_requests().await.unwrap().len(),
        4,
        "the initial attempt plus three retries, each at most at the cap"
    );
    assert!(
        elapsed >= Duration::from_millis(600) && elapsed < Duration::from_secs(5),
        "three capped waits of >= 200 ms, nowhere near 3600 s: {elapsed:?}"
    );
}

#[tokio::test]
async fn request_timeout_then_success() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(408))
        .up_to_n_times(1)
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .respond_with(ok_sse())
        .mount(&srv)
        .await;
    let items = fast_backoff(&srv.uri())
        .generate(&[user("x")])
        .collect::<Vec<_>>()
        .await;
    assert!(
        matches!(items.first(), Some(Ok(ProviderEvent::Delta(_)))),
        "{items:?}"
    );
    assert_eq!(srv.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn server_errors_retry_up_to_the_bound_then_fail() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&srv)
        .await;
    let msg = collect_err(&fast_backoff(&srv.uri())).await;
    assert!(msg.contains("503"), "{msg}");
    assert_eq!(
        srv.received_requests().await.unwrap().len(),
        4,
        "exactly the initial attempt plus three retries"
    );
}

#[tokio::test]
async fn other_client_errors_never_retry() {
    for status in [400u16, 401, 403, 404] {
        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status).set_body_string(r#"{"error":"no"}"#))
            .mount(&srv)
            .await;
        let msg = collect_err(&fast_backoff(&srv.uri())).await;
        assert!(
            msg.contains(&status.to_string()),
            "reason must carry the provider's status: {msg}"
        );
        assert_eq!(
            srv.received_requests().await.unwrap().len(),
            1,
            "no retry for {status}"
        );
    }
}

#[tokio::test]
async fn transport_failures_are_attempt_failures_counted_to_the_bound() {
    // Pre-stream connection death (no response bytes): same policy —
    // 1 + 3 attempts, then fail.
    let fake = common::spawn(vec![Plan::CloseNow]);
    let provider = fast_backoff(&fake.url);
    let msg = collect_err(&provider).await;
    assert!(msg.contains("unreachable"), "{msg}");
    assert_eq!(fake.requests.load(std::sync::atomic::Ordering::SeqCst), 4);
}

#[tokio::test]
async fn connection_refused_fails_within_the_same_bound() {
    // A closed port: nothing can answer, the bound still holds.
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let a = l.local_addr().unwrap();
        drop(l);
        a
    };
    let provider = fast_backoff(&format!("http://{closed}"));
    let msg = collect_err(&provider).await;
    assert!(msg.contains("unreachable"), "{msg}");
}

#[tokio::test]
async fn a_non_seconds_retry_after_counts_as_absent() {
    // The spec's carve-out, pinned: an HTTP-date Retry-After must read as
    // ABSENT, not be parsed. A DISTANT-FUTURE date is the strict witness:
    // an implementation that parses and obeys it — even capped at the
    // retry-after ceiling — waits far past the bound below, while the
    // absent-reading retries on the ~10ms backoff. A past date would pass
    // under both readings (round-4 review).
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "Sun, 24 Oct 2100 07:28:00 GMT"),
        )
        .up_to_n_times(1)
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ok_sse())
        .mount(&srv)
        .await;
    let t0 = Instant::now();
    let items = fast_backoff(&srv.uri())
        .generate(&[user("x")])
        .collect::<Vec<_>>()
        .await;
    assert!(
        matches!(items.first(), Some(Ok(ProviderEvent::Delta(_)))),
        "the retry succeeds on the date form: {items:?}"
    );
    assert_eq!(srv.received_requests().await.unwrap().len(), 2);
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "the date form must not be parsed and obeyed (even a capped wait \
         to the far-future date exceeds this bound): {:?}",
        t0.elapsed()
    );
}

#[tokio::test]
async fn the_retry_wait_is_not_charged_to_the_first_delta_budget() {
    // Spec clause ("Stalled streams fail within bounded time"): the
    // first-delta budget is not charged for time spent waiting BETWEEN
    // attempts. A 429 obeys a 1 s Retry-After while the per-attempt
    // first-token budget is 300 ms: a global deadline armed at the
    // first send would kill the turn in the wait; the per-attempt arm
    // completes the second attempt normally.
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "1"))
        .up_to_n_times(1)
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ok_sse())
        .mount(&srv)
        .await;
    let provider = HttpProvider::new(srv.uri(), "gpt-test", Some("sk-test".to_string()))
        .with_first_token_budget(Duration::from_millis(300))
        .with_idle_budget(Duration::from_millis(300));
    let items = provider.generate(&[user("x")]).collect::<Vec<_>>().await;
    assert_eq!(
        items.len(),
        2,
        "delta then Done — never the budget Err: {items:?}"
    );
    assert!(matches!(items[0], Ok(ProviderEvent::Delta(_))));
    assert!(matches!(items[1], Ok(ProviderEvent::Done(_))));
    assert_eq!(srv.received_requests().await.unwrap().len(), 2);
}
