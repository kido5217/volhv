//! HttpProvider wire contract (llm-turn tasks 3.1–3.3): the outgoing
//! request shape, SSE parsing (deltas, meta, tolerance), and terminal
//! events — clean close, missing sentinel, embedded error payload, and a
//! mid-body drop. Canned whole-body streams run through wiremock (3.1,
//! 3.2, and the canned 3.3 shapes); the mid-body drop uses the raw fake
//! (wiremock cannot die mid-body).

mod common;

use common::{End, Plan};
use futures_util::StreamExt;
use server::provider::{
    ChatMessage, ChatRole, CompletionMeta, HttpProvider, Provider, ProviderError, ProviderEvent,
    Usage,
};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn provider_for(url: &str) -> HttpProvider {
    HttpProvider::new(url, "gpt-test", Some("sk-test".to_string()))
}

fn user(text: &str) -> ChatMessage {
    ChatMessage {
        role: ChatRole::User,
        content: text.to_string(),
    }
}

async fn collect(p: &HttpProvider, prompt: &str) -> Vec<Result<ProviderEvent, ProviderError>> {
    p.generate(&[user(prompt)]).collect().await
}

fn delta(text: &str) -> String {
    format!(r#"{{"choices":[{{"delta":{{"content":"{text}"}}}}]}}"#)
}

fn sse_body(events: &[String], done: bool) -> String {
    let mut s = String::new();
    for e in events {
        s.push_str(&format!("data: {e}\n\n"));
    }
    if done {
        s.push_str("data: [DONE]\n\n");
    }
    s
}

fn canned(events: &[String], done: bool) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(sse_body(events, done))
}

// ---------------------------------------------------------------- task 3.1

#[tokio::test]
async fn request_shape_post_chat_completions_bearer_and_body() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(canned(&[delta("a")], true))
        .mount(&srv)
        .await;
    let items = collect(&provider_for(&srv.uri()), "hi there").await;
    assert_eq!(items.len(), 2, "delta + Done");

    let reqs = srv.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 1, "exactly one request");
    let r = &reqs[0];
    assert_eq!(r.url.path(), "/chat/completions");
    assert_eq!(r.method.as_str(), "POST");
    assert_eq!(
        r.headers.get("authorization").and_then(|v| v.to_str().ok()),
        Some("Bearer sk-test")
    );
    let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(body["model"], "gpt-test");
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["messages"][0]["content"], "hi there");
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"]["include_usage"], true);
}

#[tokio::test]
async fn calls_are_stateless_the_second_request_knows_only_its_own_prompt() {
    // llm-provider "Calls are stateless": each request is built from THIS
    // turn's prompt and the settings, nothing else. Two turns on one
    // provider; the second body must not carry the first turn's text.
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(canned(&[delta("a")], true))
        .mount(&srv)
        .await;
    let provider = provider_for(&srv.uri());
    collect(&provider, "first turn secret").await;
    collect(&provider, "second turn").await;

    let reqs = srv.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 2);
    let body1: serde_json::Value = serde_json::from_slice(&reqs[0].body).unwrap();
    let body2: serde_json::Value = serde_json::from_slice(&reqs[1].body).unwrap();
    assert_eq!(body2["messages"][0]["content"], "second turn");
    assert_eq!(
        body2["messages"].as_array().unwrap().len(),
        body1["messages"].as_array().unwrap().len(),
        "no conversation state accretes across calls"
    );
    assert!(
        !String::from_utf8_lossy(&reqs[1].body).contains("first turn secret"),
        "the second request leaked the first turn's prompt"
    );
}

#[tokio::test]
async fn accessors_report_configured_identity() {
    // The envelope's url records the settings url verbatim; the request
    // goes to {url}/chat/completions.
    let p = provider_for("https://api.example.com/v1/");
    assert_eq!(p.model(), "gpt-test");
    assert_eq!(p.endpoint(), "https://api.example.com/v1/");
    assert!(p.ready());
}

#[tokio::test]
async fn missing_key_fails_naming_only_llm_key_with_zero_requests() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(canned(&[delta("a")], true))
        .mount(&srv)
        .await;
    let p = HttpProvider::new(srv.uri(), "gpt-test", None);
    assert!(!p.ready(), "no key: not ready");
    let items = collect(&p, "hi").await;
    assert_eq!(items.len(), 1, "single terminal Err");
    let msg = items[0].as_ref().unwrap_err().to_string();
    assert!(msg.contains("llm.key"), "{msg}");
    assert!(
        !msg.contains("gpt-test") && !msg.contains(&srv.uri()),
        "names llm.key and nothing else: {msg}"
    );
    assert!(
        srv.received_requests().await.unwrap().is_empty(),
        "zero requests"
    );
}

// ---------------------------------------------------------------- task 3.2

#[tokio::test]
async fn complete_stream_yields_deltas_then_done_with_usage_and_finish() {
    let srv = MockServer::start().await;
    let events = vec![
        delta("Hel"),
        delta("lo"),
        r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#.to_string(),
        r#"{"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":3}}"#.to_string(),
    ];
    Mock::given(method("POST"))
        .respond_with(canned(&events, true))
        .mount(&srv)
        .await;
    let items = collect(&provider_for(&srv.uri()), "x").await;
    assert_eq!(
        items,
        vec![
            Ok(ProviderEvent::Delta("Hel".into())),
            Ok(ProviderEvent::Delta("lo".into())),
            Ok(ProviderEvent::Done(CompletionMeta {
                usage: Some(Usage {
                    input: 7,
                    output: 3
                }),
                finish_reason: Some("stop".into()),
            })),
        ],
        "deltas exactly once in order, Done terminal and LAST (usage chunk after the finish chunk still rides the Done)"
    );
}

#[tokio::test]
async fn keepalive_comments_and_unknown_fields_are_tolerated() {
    let srv = MockServer::start().await;
    let body = ": keepalive\n\n\
                data: {\"choices\":[{\"delta\":{\"content\":\"a\"},\"vendor_meta\":42}],\"system_fingerprint\":\"fp\"}\n\n\
                : keepalive\n\n\
                data: {\"choices\":[{\"delta\":{\"content\":\"b\"},\"logprobs\":null}],\"x\":null}\n\n\
                data: [DONE]\n\n";
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&srv)
        .await;
    let items = collect(&provider_for(&srv.uri()), "x").await;
    assert_eq!(
        items,
        vec![
            Ok(ProviderEvent::Delta("a".into())),
            Ok(ProviderEvent::Delta("b".into())),
            Ok(ProviderEvent::Done(CompletionMeta {
                usage: None,
                finish_reason: None
            })),
        ]
    );
}

#[tokio::test]
async fn crlf_lines_and_spaceless_data_prefixes_parse() {
    let srv = MockServer::start().await;
    let body = "data:{\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\r\n\r\ndata: [DONE]\r\n\r\n";
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&srv)
        .await;
    let items = collect(&provider_for(&srv.uri()), "x").await;
    assert_eq!(
        items,
        vec![
            Ok(ProviderEvent::Delta("x".into())),
            Ok(ProviderEvent::Done(CompletionMeta {
                usage: None,
                finish_reason: None
            })),
        ]
    );
}

#[tokio::test]
async fn half_usage_pair_is_reported_as_absent_never_guessed() {
    let srv = MockServer::start().await;
    let events = vec![delta("a"), r#"{"usage":{"prompt_tokens":5}}"#.to_string()];
    Mock::given(method("POST"))
        .respond_with(canned(&events, true))
        .mount(&srv)
        .await;
    let items = collect(&provider_for(&srv.uri()), "x").await;
    let ProviderEvent::Done(meta) = items.last().unwrap().as_ref().unwrap() else {
        panic!("no Done")
    };
    assert_eq!(meta.usage, None, "one-count usage is absent, never guessed");
}

// ---------------------------------------------------------------- task 3.3

#[tokio::test]
async fn sentinel_close_without_finish_reason_is_done_with_reason_absent() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(canned(&[delta("a")], true))
        .mount(&srv)
        .await;
    let items = collect(&provider_for(&srv.uri()), "x").await;
    assert_eq!(
        items.last(),
        Some(&Ok(ProviderEvent::Done(CompletionMeta {
            usage: None,
            finish_reason: None,
        }))),
        "sentinel close is a completion; the reason stays absent"
    );
}

#[tokio::test]
async fn length_finish_reason_is_completion_not_error() {
    // D3: `finish_reason: length` is a completion.
    let srv = MockServer::start().await;
    let events = vec![
        delta("a"),
        r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#.to_string(),
    ];
    Mock::given(method("POST"))
        .respond_with(canned(&events, true))
        .mount(&srv)
        .await;
    let items = collect(&provider_for(&srv.uri()), "x").await;
    let ProviderEvent::Done(meta) = items.last().unwrap().as_ref().unwrap() else {
        panic!("no Done")
    };
    assert_eq!(meta.finish_reason.as_deref(), Some("length"));
}

#[tokio::test]
async fn stream_without_sentinel_is_failure_after_its_deltas() {
    // The close without the sentinel never looks like a happy end: it
    // fails (reason names the close), never a zero-usage success.
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(canned(&[delta("a"), delta("b")], false))
        .mount(&srv)
        .await;
    let items = collect(&provider_for(&srv.uri()), "x").await;
    assert_eq!(
        items.len(),
        3,
        "two deltas then the terminal Err: {items:?}"
    );
    assert!(matches!(items[0], Ok(ProviderEvent::Delta(_))));
    assert!(matches!(items[1], Ok(ProviderEvent::Delta(_))));
    assert!(items[2].is_err());
    let msg = items[2].as_ref().unwrap_err().to_string();
    assert!(msg.contains("before completion"), "{msg}");
}

#[tokio::test]
async fn embedded_error_payload_fails_with_the_providers_reason() {
    let srv = MockServer::start().await;
    let events = vec![
        delta("par"),
        r#"{"error":{"message":"context length exceeded"}}"#.to_string(),
    ];
    Mock::given(method("POST"))
        .respond_with(canned(&events, false))
        .mount(&srv)
        .await;
    let items = collect(&provider_for(&srv.uri()), "x").await;
    assert_eq!(items.len(), 2, "delta then terminal Err: {items:?}");
    assert!(items[0].is_ok());
    let msg = items[1].as_ref().unwrap_err().to_string();
    assert!(msg.contains("context length exceeded"), "{msg}");
}

#[tokio::test]
async fn mid_body_drop_fails_after_delivered_deltas() {
    // Raw socket: headers + one event, then the connection dies with no
    // sentinel and no terminating chunk. Deltas already delivered stay
    // delivered (they rode to the fan-out); the stream still fails.
    let fake = common::spawn(vec![Plan::Sse {
        events: vec![delta("partial")],
        end: End::Eof,
        gap_ms: 0,
    }]);
    let items = collect(&provider_for(&fake.url), "x").await;
    assert_eq!(items.len(), 2, "delta then terminal Err: {items:?}");
    assert_eq!(items[0], Ok(ProviderEvent::Delta("partial".into())));
    assert!(items[1].is_err());
}

#[tokio::test]
async fn bytes_after_the_sentinel_are_ignored() {
    // The covenant's last prong, pinned: the terminal flag stops the
    // stream at [DONE], so post-sentinel bytes — an echo, a second
    // provider's trailer, garbage — reach neither the caller nor a
    // second terminal event.
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(format!(
                    "data: [DONE]\n\ndata: {}\n\ndata: not even json\n\n",
                    delta("ghost")
                )),
        )
        .mount(&srv)
        .await;
    let items = collect(&provider_for(&srv.uri()), "hi").await;
    assert_eq!(
        items.len(),
        1,
        "exactly the Done the sentinel mints, nothing after: {items:?}"
    );
    assert!(
        matches!(items[0], Ok(ProviderEvent::Done(_))),
        "clean sentinel close completes: {items:?}"
    );
}

#[tokio::test]
async fn an_undecodable_data_payload_is_terminal_never_skipped() {
    // D3's tolerance is about FIELDS, not whole payloads: a data line
    // that is neither [DONE] nor a decodable chunk — here an error
    // payload shaped `{"error":..,"choices":null}`, which fails the
    // chunk schema — must kill the stream. Dropping it and letting the
    // later [DONE] complete would COMMIT TRUNCATED TEXT as a success.
    let srv = MockServer::start().await;
    let body = format!(
        "data: {}\n\ndata: {{\"error\":{{\"message\":\"gpu died\"}},\"choices\":null}}\n\ndata: {}\n\ndata: [DONE]\n\n",
        delta("kept"),
        delta("never")
    );
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&srv)
        .await;
    let items = collect(&provider_for(&srv.uri()), "x").await;
    assert_eq!(
        items.len(),
        2,
        "the delta, then the terminal Err: {items:?}"
    );
    assert_eq!(items[0], Ok(ProviderEvent::Delta("kept".into())));
    let msg = items[1].as_ref().unwrap_err().to_string();
    assert!(msg.contains("undecodable"), "{msg}");
}

#[tokio::test]
async fn an_unterminated_line_past_the_bound_fails_the_stream() {
    // The idle clock fires only between dispatched events, so bytes
    // without ANY newline grow the line buffer inside one budget. Past
    // the bound it is a terminal failure, not an ever-growing Vec.
    let srv = MockServer::start().await;
    let body = format!("data: {}", "a".repeat(1 << 20));
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&srv)
        .await;
    let items = collect(&provider_for(&srv.uri()), "x").await;
    assert_eq!(items.len(), 1, "one terminal Err: {items:?}");
    let msg = items[0].as_ref().unwrap_err().to_string();
    assert!(msg.contains("line exceeded"), "{msg}");
}

#[tokio::test]
async fn data_lines_piling_past_the_event_bound_fail_the_stream() {
    // The line bound alone is not enough: terminated `data:` lines
    // without a blank delimiter accumulate into ONE event. Bound that
    // too, or keep-alive-shaped lines cap-bypass the whole guard.
    let srv = MockServer::start().await;
    let body = "data: {\"x\":1}\n".repeat(700_000); // 4.9 MB of payload, no dispatch
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&srv)
        .await;
    let items = collect(&provider_for(&srv.uri()), "x").await;
    assert_eq!(items.len(), 1, "one terminal Err: {items:?}");
    let msg = items[0].as_ref().unwrap_err().to_string();
    assert!(msg.contains("event exceeded"), "{msg}");
}

#[tokio::test]
async fn empty_data_lines_still_hit_the_event_bound() {
    // Payload-only counting bypass: `data:` lines with no payload add
    // Vec entries while the byte counter never moves. With per-line
    // overhead charged, the same stream fails like any other.
    let srv = MockServer::start().await;
    let body = "data: \n".repeat(200_000); // 200k empty lines, no dispatch
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&srv)
        .await;
    let items = collect(&provider_for(&srv.uri()), "x").await;
    assert_eq!(items.len(), 1, "one terminal Err: {items:?}");
    let msg = items[0].as_ref().unwrap_err().to_string();
    assert!(msg.contains("event exceeded"), "{msg}");
}

#[tokio::test]
async fn an_oversized_line_is_caught_even_with_its_newline_in_tow() {
    // The check must not live only on the unterminated tail: a comment
    // line past the bound, complete in one read, is consumed and
    // dropped by the parser and charges no accumulator at all — the
    // in-loop line check is what catches it.
    let srv = MockServer::start().await;
    let body = format!(":{}\n", "c".repeat((1 << 20) + 64));
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&srv)
        .await;
    let items = collect(&provider_for(&srv.uri()), "x").await;
    assert_eq!(items.len(), 1, "one terminal Err: {items:?}");
    let msg = items[0].as_ref().unwrap_err().to_string();
    assert!(msg.contains("line exceeded"), "{msg}");
}
