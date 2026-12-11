//! Static client serving from the server origin (walking-skeleton task
//! 7.4): page + wasm fetched same-origin, the entry is cache-suppressed,
//! the SPA fallback answers deep paths, API routes are never shadowed,
//! and served bytes carry no third-party CDN references.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use server::app::AppState;
use server::provider::ScriptedProvider;
use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ProjectsSettings, ServerSettings,
    Settings,
};
use server::store::BlockStore;
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

fn db_settings(path: &std::path::Path) -> Settings {
    Settings {
        llm: LlmSettings {
            url: "https://x.test".into(),
            model_id: "m".into(),
            key: None,
        },
        log: LogSettings::default(),
        database: DatabaseSettings {
            url: format!("sqlite://{}", path.display()),
        },
        server: ServerSettings {
            listen: DEFAULT_LISTEN.into(),
        },
        projects: ProjectsSettings { roots: vec![] },
    }
}

/// A stand-in `pnpm build` output: entry, hashed JS, wasm binary blob.
fn fake_dist(dir: &TempDir) -> std::path::PathBuf {
    let dist = dir.path().join("dist");
    std::fs::create_dir_all(dist.join("assets")).unwrap();
    std::fs::write(
        dist.join("index.html"),
        r#"<!doctype html><script type="module" src="/assets/index-test.js"></script>"#,
    )
    .unwrap();
    std::fs::write(
        dist.join("assets/index-test.js"),
        br#"const v="1.19.1";fetch("/blocks");"#,
    )
    .unwrap();
    // Binary noise that must survive the trip byte-for-byte, minus the
    // pnpm-build scrub: no URL substrings planted here.
    std::fs::write(
        dist.join("assets/loro-test.wasm"),
        (0u8..=255).cycle().take(4096).collect::<Vec<u8>>(),
    )
    .unwrap();
    dist
}

async fn grab(router: axum::Router, uri: &str) -> (StatusCode, Vec<(String, String)>, Vec<u8>) {
    let res: Response = router
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let headers = res
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_lowercase(),
                v.to_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, headers, body)
}

#[tokio::test]
async fn client_is_served_from_the_server_origin() {
    let dir = TempDir::new().unwrap();
    let dist = fake_dist(&dir);
    let store = Arc::new(
        BlockStore::open(&db_settings(&dir.path().join("web.db")))
            .await
            .unwrap(),
    );
    let state = Arc::new(
        AppState::open(store.clone(), Arc::new(ScriptedProvider::new("x")))
            .await
            .unwrap(),
    );

    // /blocks must still answer JSON (the API is not shadowed by the mount).
    let (status, _, body) = grab(state.router_with_web(Some(dist.clone())), "/blocks").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"[]");

    // Entry: served with the cache-suppressing directive.
    let (status, headers, body) = grab(state.router_with_web(Some(dist.clone())), "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "cache-control" && v == "no-store"),
        "entry must be no-store, got {headers:?}"
    );
    assert!(String::from_utf8_lossy(&body).contains("index-test.js"));

    // Hashed JS and the wasm binary come from the same origin.
    let (status, _, body) = grab(
        state.router_with_web(Some(dist.clone())),
        "/assets/index-test.js",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.windows(6).any(|w| w == b"1.19.1"));
    let (status, headers, wasm) = grab(
        state.router_with_web(Some(dist.clone())),
        "/assets/loro-test.wasm",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(wasm.len(), 4096, "wasm bytes intact");
    // Browsers refuse to instantiate a WebAssembly.Response whose MIME type
    // is not application/wasm — the wasm file name must drive the header.
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "content-type" && v.starts_with("application/wasm")),
        "wasm must serve as application/wasm, got {headers:?}"
    );

    // SPA fallback: deep paths answer with the entry (the client owns routing).
    let (status, _, body) = grab(state.router_with_web(Some(dist.clone())), "/deep/block/1").await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("index-test.js"));

    // Static scan of every SERVED byte: no third-party CDN URLs anywhere
    // (memory: the server must ship the CRDT runtime itself).
    for uri in ["/", "/assets/index-test.js", "/assets/loro-test.wasm"] {
        let (_, _, bytes) = grab(state.router_with_web(Some(dist.clone())), uri).await;
        for needle in [
            b"unpkg".as_slice(),
            b"jsdelivr".as_slice(),
            b"cdn.".as_slice(),
        ] {
            assert!(
                !bytes.windows(needle.len()).any(|w| w == needle),
                "{uri} references a CDN"
            );
        }
    }

    // No dist at all -> the API surface stands alone (headless deploys).
    let (status, _, body) = grab(state.router_with_web(None), "/deep/nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let _ = body;
}

#[tokio::test]
async fn missing_index_means_no_static_mount() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(
        BlockStore::open(&db_settings(&dir.path().join("empty.db")))
            .await
            .unwrap(),
    );
    let state = Arc::new(
        AppState::open(store, Arc::new(ScriptedProvider::new("x")))
            .await
            .unwrap(),
    );
    let empty = dir.path().join("no-dist");
    std::fs::create_dir(&empty).unwrap();
    let (status, _, _) = grab(state.router_with_web(Some(empty)), "/").await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a dist without index.html must not mount"
    );
}
