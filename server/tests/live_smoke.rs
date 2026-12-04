//! Live smoke test (llm-turn 6.1): ONE real turn against the resolved
//! `[llm]` endpoint — `cargo test -p server -- --ignored --show-output`
//! (`--show-output` so the skip marker and the dialect record are
//! visible: cargo hides stdout of PASSING tests by default, and a
//! green run with no output would not say whether a turn actually ran).
//!
//! Supply channel is the file layer ONLY: cargo pins an integration
//! test's working directory to `server/` no matter where it was invoked,
//! so this test resolves explicitly from the repo root
//! (`CARGO_MANIFEST_DIR`'s parent) — the same `volhv.toml` both READMEs
//! tell the operator to create. No env supply, no defaults masquerading
//! as a run: with no file, or a file whose `[llm]` key is absent/empty,
//! the test self-skips cleanly and prints the marker line below, so a
//! skip can never be misrecorded as a run.
//!
//! Gateway dialect record (the null-tolerance question of design D3):
//! every REAL run prints whether the gateway sent the final usage chunk
//! (provenance `usage` non-null) and what `finish_reason` arrived.
//! RECORDED 2026-12-04 against `https://ai.kido.ws/v1` /
//! `Qwen3.8-Flash-Next`: the gateway DOES send the usage chunk (provenance
//! `usage` populated: in/out token counts), `finish_reason: "stop"`,
//! ttft 1259 ms / total 1343 ms. Null-tolerance stays as defensive
//! handling for providers that omit it, but the real dialect reports.

use server::app::AppState;
use server::provider::HttpProvider;
use server::settings::FileSelection;
use server::store::{BlockKind, BlockStore};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
#[ignore = "drives one real, billable turn: run with `cargo test -p server -- --ignored --show-output`"]
async fn live_smoke_one_turn_against_resolved_endpoint() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root is server/'s parent");
    let config = root.join("volhv.toml");
    // Resolve only through the same `resolve()` the binary uses; a broken
    // config is a loud failure, never a silent skip.
    let settings = if config.exists() {
        match server::settings::resolve(FileSelection::Explicit(config.clone())) {
            Ok(s) => s,
            Err(e) => panic!("repo-root volhv.toml failed to resolve: {e}"),
        }
    } else {
        skip("no volhv.toml at the repo root");
        return;
    };
    // Existence only, via the single plaintext accessor; the value never
    // reaches any print, assert, or artifact of this test. Same notion of
    // "configured" as the server gate (settings layer): absent or empty,
    // exactly — no second definition here.
    if settings
        .llm
        .key
        .as_ref()
        .is_none_or(|k| k.expose().is_empty())
    {
        skip("[llm] key is absent or empty");
        return;
    }

    // The turn runs against the operator's endpoint but writes to a
    // throwaway store: the smoke tests the provider leg, never the
    // operator's own dev.db.
    let dir = TempDir::new().unwrap();
    let mut settings = settings;
    settings.database.url = format!("sqlite://{}", dir.path().join("live-smoke.db").display());
    let store = Arc::new(BlockStore::open(&settings).await.unwrap());
    let provider = Arc::new(HttpProvider::from_settings(&settings.llm));
    let state = Arc::new(AppState::open(store.clone(), provider).await.unwrap());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, state.router()).await.unwrap();
    });

    let (status, body) = crud(addr, "POST", "/turn", LIVE_PROMPT).await;
    assert_eq!(status, 202, "the live server must accept the turn: {body}");
    let prompt_id = serde_json::from_str::<serde_json::Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // One live generation, budgets included, gets a generous deadline;
    // polling the store is the whole observation surface.
    let history = wait_rows(&store, 2).await;
    server.abort();

    let response = &history[1];
    assert_eq!(response.kind, BlockKind::Response);
    assert_eq!(
        response.parent_id.as_ref().map(|p| p.to_string()),
        Some(prompt_id.clone())
    );
    let text = serde_json::from_str::<serde_json::Value>(&response.payload).unwrap()["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!text.is_empty(), "the live answer must carry text");

    // The provenance envelope: identity always, usage/finish_reason only
    // as reported. The prints ARE the dialect record this test documents.
    let prov = response
        .provenance
        .as_ref()
        .expect("a live turn must commit provenance");
    let prov: serde_json::Value = serde_json::from_str(prov).unwrap();
    assert_eq!(prov["model"], serde_json::json!(settings.llm.model_id));
    assert_eq!(prov["url"], serde_json::json!(settings.llm.url));
    assert!(prov["timing"]["total_ms"].is_number(), "total_ms measured");
    println!("live smoke answer: {text:?}");
    println!(
        "usage chunk: {}",
        if prov["usage"].is_object() {
            "SENT by gateway (provenance usage populated)"
        } else {
            "NOT SENT by gateway (provenance usage null)"
        }
    );
    println!("finish_reason: {}", prov["finish_reason"]);
    println!(
        "timing: ttft_ms={} total_ms={}",
        prov["timing"]["ttft_ms"], prov["timing"]["total_ms"]
    );
}

/// The exact self-skip contract (tasks 6.1): one marker line, then a
/// clean pass — never a silent green.
fn skip(why: &str) {
    println!("no key resolved — live smoke NOT executed ({why})");
}

/// Short, cheap, and unmistakable if it echoes back.
const LIVE_PROMPT: &str = r#"{"text": "Reply with exactly: volhv live smoke ok"}"#;

async fn wait_rows(store: &BlockStore, len: usize) -> Vec<server::store::Block> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    loop {
        let history = store.history().await.unwrap();
        if history.len() >= len {
            return history;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "live turn never committed both rows (want {len}, got {})",
            history.len()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Raw HTTP/1.1 close-term client, same no-library shape as the e2e
/// suites. POSTs carry the Content-Type the /turn gate requires.
async fn crud(addr: std::net::SocketAddr, method: &str, path: &str, body: &str) -> (u16, String) {
    let ctype = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/json\r\n"
    };
    let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\nConnection: close\r\n{ctype}\r\n{body}",
        body.len()
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    sock.read_to_end(&mut raw).await.unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("head");
    let head = String::from_utf8_lossy(&raw[..split]).to_lowercase();
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .expect("status")
        .parse()
        .unwrap();
    (
        status,
        String::from_utf8_lossy(&raw[split + 4..]).to_string(),
    )
}
