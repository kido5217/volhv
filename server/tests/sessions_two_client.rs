//! Sessions change task 5.1 — two-client end-to-end on the opinion lane.
//!
//! Independent Loro replicas (what a browser is) drive the full lane
//! through real WS frames against a booted server: create → split →
//! rename → tip-move → tombstone, with the OTHER replica's doc as the
//! convergence judge. The assertions that matter are the negative ones
//! the design rests on: splits mint zero block rows, a placement-touch
//! severs and persists nothing, a shape failure err-4s without killing
//! the connection, and neither failure ever reaches the other client.
//!
//! The preview axis rides the same fixtures: B's `/debug/context` at
//! each tip shows the shared prefix and the divergent tails.

use futures_util::{SinkExt, StreamExt};
use loro::{LoroDoc, LoroValue};
use server::app::AppState;
use server::provider::ScriptedProvider;
use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ProjectsSettings, ServerSettings,
    Settings,
};
use server::store::BlockStore;
use server::sync::{TAG_EPHEMERAL, TAG_ERR, TAG_HELLO, TAG_UPDATE, hello_payload};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

const ALPHA: &str = "/projects/alpha";

fn settings(path: &std::path::Path) -> Settings {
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
        projects: ProjectsSettings {
            roots: vec![ALPHA.into(), "/projects/beta".into()],
        },
    }
}

async fn open_state(dir: &TempDir, text: &str) -> Arc<AppState> {
    let store = Arc::new(
        BlockStore::open(&settings(&dir.path().join("two.db")))
            .await
            .unwrap(),
    );
    // Serve-equivalent wiring: the [projects] roots the schema pass checks
    // against arrive exactly as `serve` threads them from settings.
    Arc::new(
        AppState::with_project_roots(
            store,
            Arc::new(ScriptedProvider::new(text).chunk_size(8)),
            settings(&dir.path().join("two.db")).projects.roots,
        )
        .await
        .unwrap(),
    )
}

async fn serve_on(state: &Arc<AppState>) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = state.router();
    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (addr, handle)
}

async fn wait_rows(store: &BlockStore, len: usize) -> Vec<server::store::Block> {
    for _ in 0..200 {
        let h = store.history().await.unwrap();
        if h.len() >= len {
            return h;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("history never reached {len}");
}

/// POST /turn retrying only the legitimate busy-409 (serve_e2e precedent).
async fn turn(addr: SocketAddr, body: &str) -> (u16, serde_json::Value) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (status, text) = crud(addr, "POST", "/turn", body).await;
        if status != 409 {
            let json = if text.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::from_str(&text).unwrap()
            };
            return (status, json);
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server {addr} never released its turn slot"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Raw HTTP/1.1 client (no library in the e2e path, serve_e2e precedent).
async fn crud(addr: SocketAddr, method: &str, path: &str, body: &str) -> (u16, String) {
    let ctype = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/json\r\n"
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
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

// ------------------------------------------------------------ replicas

struct Rep {
    doc: LoroDoc,
    ws: WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
}

impl Rep {
    /// Join like a page: hello with an empty VV, import the catch-up.
    async fn join(addr: SocketAddr) -> Rep {
        let (mut ws, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
        let doc = LoroDoc::new();
        let vv = doc
            .frontiers_to_vv(&doc.state_frontiers())
            .unwrap_or_default()
            .encode();
        let mut hello = vec![TAG_HELLO];
        hello.append(&mut hello_payload(loro::LORO_VERSION, &vv));
        ws.send(Message::Binary(hello.into())).await.unwrap();
        Rep { doc, ws }
    }

    async fn frame(&mut self) -> Option<Vec<u8>> {
        self.frame_labeled("unlabeled").await
    }

    async fn frame_labeled(&mut self, what: &str) -> Option<Vec<u8>> {
        match tokio::time::timeout(Duration::from_secs(5), self.ws.next()).await {
            Err(_) => panic!("frame timeout waiting for: {what}"),
            Ok(None) => panic!("connection closed unexpectedly"),
            Ok(Some(Err(e))) => panic!("ws transport error: {e}"),
            Ok(Some(Ok(Message::Binary(b)))) => Some(b.to_vec()),
            Ok(Some(Ok(Message::Close(_)))) => panic!("connection closed by server"),
            Ok(Some(Ok(_))) => Some(Vec::new()), // ping/pong — treat as empty
        }
    }

    /// Import updates until `pred` holds; any err frame is a test failure
    /// with `what` as the context. Ephemeral frames are turn noise.
    async fn sync_until(&mut self, pred: impl Fn(&LoroDoc) -> bool, what: &str) {
        for _ in 0..32 {
            if pred(&self.doc) {
                return;
            }
            let Some(f) = self.frame_labeled(what).await else {
                continue;
            };
            match f.first().copied() {
                Some(TAG_UPDATE) => {
                    self.doc.import(&f[1..]).unwrap();
                }
                Some(TAG_EPHEMERAL) => {}
                Some(TAG_ERR) => {
                    let code = f.get(1).copied().unwrap_or(0);
                    let reason = String::from_utf8_lossy(&f[2..]).to_string();
                    panic!("err-{code} `{reason}` while waiting for {what}");
                }
                _ => {}
            }
        }
        panic!("document never satisfied the condition: {what}");
    }

    /// Fire-and-forget variant for the negative tests: send one staged
    /// 0x02 frame and return without touching the reply stream — the
    /// caller reads the err frame or the sever itself.
    async fn stage_open(&mut self, write: impl FnOnce(&LoroDoc)) {
        let floor = self
            .doc
            .frontiers_to_vv(&self.doc.state_frontiers())
            .unwrap_or_default();
        let staging = self.doc.fork();
        write(&staging);
        let update = staging
            .export(loro::ExportMode::updates(&floor))
            .expect("staged export");
        let mut frame = vec![TAG_UPDATE];
        frame.extend_from_slice(&update);
        self.ws.send(Message::Binary(frame.into())).await.unwrap();
    }

    /// The staging lane in miniature: fork, write, export since the
    /// synced doc's VV, send one 0x02 frame, and await the relay echo —
    /// the ack — before returning (the real client's write→ack→next-write
    /// discipline; without it, two un-acked writes to the same key are
    /// CONCURRENT ops and their order is peer-id luck, not author order).
    async fn stage(&mut self, write: impl FnOnce(&LoroDoc)) {
        let floor = self
            .doc
            .frontiers_to_vv(&self.doc.state_frontiers())
            .unwrap_or_default();
        let staging = self.doc.fork();
        write(&staging);
        let update = staging
            .export(loro::ExportMode::updates(&floor))
            .expect("staged export");
        let want_ids: Vec<loro::ID> = staging.state_frontiers().iter().collect();
        let mut frame = vec![TAG_UPDATE];
        frame.extend_from_slice(&update);
        self.ws.send(Message::Binary(frame.into())).await.unwrap();
        // Await the echo (D4): the synced doc reaching the staged ops'
        // frontiers is the commit ack. Coverage, not equality — unrelated
        // server updates (turn placement) may land in between. Any err
        // frame here fails the test.
        for _ in 0..32 {
            let have = self.doc.state_frontiers();
            if want_ids.iter().all(|w| have.iter().any(|h| &h == w)) {
                return;
            }
            let Some(f) = self.frame().await else {
                continue;
            };
            match f.first().copied() {
                Some(TAG_UPDATE) => {
                    self.doc.import(&f[1..]).unwrap();
                }
                Some(TAG_EPHEMERAL) => {}
                Some(TAG_ERR) => panic!(
                    "err-{} `{}` on stage ack",
                    f.get(1).copied().unwrap_or(0),
                    String::from_utf8_lossy(&f[2..])
                ),
                _ => {}
            }
        }
        panic!("stage ack never arrived");
    }

    /// Import everything the server has already queued for this peer
    /// (quiet-period drain), so a later read of `doc` is honest: bytes
    /// an illicit relay pushed can no longer hide unread in the socket
    /// backlog. Any err frame surfacing during a drain is a contract
    /// violation for that peer — nothing legitimate errs at an idle
    /// bystander.
    async fn drain_quiet(&mut self) {
        loop {
            match tokio::time::timeout(Duration::from_millis(250), self.ws.next()).await {
                Ok(Some(Ok(Message::Binary(b)))) => match b.first().copied() {
                    Some(TAG_UPDATE) => {
                        self.doc.import(&b[1..]).unwrap();
                    }
                    Some(TAG_EPHEMERAL) => {}
                    Some(TAG_ERR) => panic!(
                        "unexpected err frame (code {}) reached a bystander mid-drain",
                        b.get(1).copied().unwrap_or(0)
                    ),
                    _ => {}
                },
                Ok(None) | Ok(Some(Ok(Message::Close(_)))) | Ok(Some(Err(_))) | Err(_) => break,
                Ok(Some(Ok(_))) => {}
            }
        }
    }

    /// Read frames expecting an err; returns (code, reason).
    async fn expect_err(&mut self) -> (u8, String) {
        loop {
            let Some(f) = self.frame().await else {
                continue;
            };
            if f.first() == Some(&TAG_ERR) {
                return (
                    f.get(1).copied().unwrap_or(0),
                    String::from_utf8_lossy(&f[2..]).to_string(),
                );
            }
            if f.first() == Some(&TAG_UPDATE) {
                self.doc.import(&f[1..]).unwrap(); // interleaved relay, keep doc live
            }
        }
    }

    /// The server severed: an err code-2 frame then a close, within the
    /// next frames. The join catch-up (and any turn ephemeral, even a
    /// turn-failure code-3 broadcast) may still be in flight when the
    /// violating frame is processed, so updates are imported and code-3
    /// err frames are skipped — but the close MUST be preceded by the
    /// code-2 this severance owes (a wrong code is a wrong contract).
    async fn expect_severed(&mut self) {
        let mut saw_code_2 = false;
        for _ in 0..8 {
            match tokio::time::timeout(Duration::from_secs(5), self.ws.next()).await {
                Err(_) => panic!("sever never arrived"),
                Ok(None) | Ok(Some(Ok(Message::Close(_)))) | Ok(Some(Err(_))) => {
                    assert!(
                        saw_code_2,
                        "connection closed without the err code-2 the sever owes"
                    );
                    return;
                }
                Ok(Some(Ok(Message::Binary(b)))) => match b.first().copied() {
                    Some(TAG_UPDATE) => {
                        self.doc.import(&b[1..]).unwrap();
                    }
                    Some(TAG_ERR) => {
                        let code = b.get(1).copied().unwrap_or(0);
                        let reason = String::from_utf8_lossy(b.get(2..).unwrap_or(&[]));
                        if code == 3 {
                            // A turn-failure broadcast rides the same err
                            // tag and may overtake the sever control
                            // message on the writer; it belongs to a
                            // failed turn, not to this severance.
                            continue;
                        }
                        assert_eq!(code, 2, "sever path sent err code {code}: {reason}");
                        saw_code_2 = true;
                    }
                    Some(TAG_EPHEMERAL) => {}
                    other => panic!("unexpected frame tag {other:?} before the sever"),
                },
                Ok(Some(Ok(_))) => {}
            }
        }
        panic!("connection stayed open past the sever window");
    }
}

fn entry(doc: &LoroDoc, map: &str, id: &str) -> Option<serde_json::Value> {
    let v = doc.get_map(map).get(id)?;
    let LoroValue::String(text) = v.into_value().ok()? else {
        return None;
    };
    serde_json::from_str(&text).ok()
}

fn order(doc: &LoroDoc, list: &str) -> Vec<String> {
    (0..)
        .map_while(|i| doc.get_movable_list(list).get(i))
        .filter_map(|v| v.into_value().ok())
        .map(|v| match v {
            LoroValue::String(t) => t.to_string(),
            other => format!("{other:?}"),
        })
        .collect()
}

// ---------------------------------------------------------------- tests

#[tokio::test(flavor = "multi_thread")]
async fn two_clients_converge_on_create_split_rename_tipmove_and_tombstone() {
    let dir = TempDir::new().unwrap();
    let state = open_state(&dir, "shared answer").await;
    let (addr, server) = serve_on(&state).await;
    let mut a = Rep::join(addr).await;
    let mut b = Rep::join(addr).await;

    // ---- A creates project p1 + session s1 (one staged frame) ----
    let p1 = "01PROJECTAAAAAAAAAAAAAAAAAAA";
    let s1 = "01SESSIONAAAAAAAAAAAAAAAAAA1";
    // Entry text is byte-exact `encodeEntry` output — the shape the real
    // browser lane sends (D3): project {name,path}; session
    // {project,title,tip}.
    let create = |doc: &LoroDoc| {
        doc.get_map("projects")
            .insert(p1, format!(r#"{{"name":"Alpha","path":"{ALPHA}/notes"}}"#))
            .unwrap();
        doc.get_movable_list("projects_order").push(p1).unwrap();
        doc.get_map("sessions")
            .insert(
                s1,
                format!(r#"{{"project":"{p1}","title":"First","tip":null}}"#),
            )
            .unwrap();
        doc.get_movable_list("sessions_order").push(s1).unwrap();
    };
    a.stage(create).await;
    a.sync_until(|d| entry(d, "sessions", s1).is_some(), "author ack")
        .await;
    b.sync_until(|d| entry(d, "sessions", s1).is_some(), "B sees s1")
        .await;

    // A real turn from scratch (s1 is the null-tip session: root commit).
    let (status, body) = turn(addr, r#"{"text":"first question"}"#).await;
    assert_eq!(status, 202);
    let prompt_id = body["id"].as_str().unwrap().to_string();
    let history = wait_rows(&state.store, 2).await;
    assert!(
        history[0].parent_id.is_none(),
        "the null-tip session's first prompt commits as a root block"
    );
    let response_id = history[1].id.clone();
    a.sync_until(
        |d| order(d, "order").contains(&prompt_id),
        "A sees placement",
    )
    .await;
    b.sync_until(
        |d| order(d, "order").contains(&response_id),
        "B sees response",
    )
    .await;

    // ---- split: s2 at the PROMPT, server-blind relay, zero block rows ----
    let rows_before = state.store.history().await.unwrap().len();
    let s2 = "01SESSIONAAAAAAAAAAAAAAAAAA2";
    a.stage(|doc| {
        doc.get_map("sessions")
            .insert(
                s2,
                format!(r#"{{"project":"{p1}","title":"Split","tip":"{prompt_id}"}}"#),
            )
            .unwrap();
        doc.get_movable_list("sessions_order").push(s2).unwrap();
    })
    .await;
    b.sync_until(|d| entry(d, "sessions", s2).is_some(), "B sees the split")
        .await;
    assert_eq!(
        b.doc.get_map("sessions").keys().count(),
        2,
        "exactly one entry per split — no duplicates from the relay"
    );
    assert_eq!(
        order(&b.doc, "sessions_order")
            .iter()
            .filter(|id| id.as_str() == s2)
            .count(),
        1,
        "the order list carries the split id once"
    );
    assert_eq!(
        state.store.history().await.unwrap().len(),
        rows_before,
        "a split created zero block rows — the server stayed blind to it"
    );

    // ---- rename s1: a rewrite of the same entry key ----
    a.stage(|doc| {
        doc.get_map("sessions")
            .insert(
                s1,
                format!(r#"{{"project":"{p1}","title":"Renamed first","tip":null,"extra":"rides along"}}"#),
            )
            .unwrap();
    })
    .await;
    b.sync_until(
        |d| {
            entry(d, "sessions", s1).map(|e| e["title"].clone())
                == Some(serde_json::json!("Renamed first"))
        },
        "B sees the rename",
    )
    .await;
    assert_eq!(
        entry(&b.doc, "sessions", s1).unwrap()["extra"],
        "rides along",
        "unknown fields relay verbatim"
    );

    // ---- preview at each tip: shared prefix, divergent tails ----
    let (status, preview_r) = crud(
        addr,
        "GET",
        &format!("/debug/context?parent={response_id}"),
        "",
    )
    .await;
    assert_eq!(status, 200);
    let (status, preview_p) = crud(
        addr,
        "GET",
        &format!("/debug/context?parent={prompt_id}"),
        "",
    )
    .await;
    assert_eq!(status, 200);
    let shared: serde_json::Value = serde_json::from_str(&preview_r).unwrap();
    let split_side: serde_json::Value = serde_json::from_str(&preview_p).unwrap();
    let shared = &shared["messages"];
    let split_side = &split_side["messages"];
    assert_eq!(shared[0], split_side[0], "the shared prefix is identical");
    assert_eq!(
        split_side.as_array().unwrap().len(),
        1,
        "the split side ends at the prompt"
    );
    assert_eq!(
        shared.as_array().unwrap().len(),
        2,
        "the continued side carries the response tail"
    );

    // ---- tip-move: s2's tip advances to the new response ----
    a.stage(|doc| {
        doc.get_map("sessions")
            .insert(
                s2,
                format!(r#"{{"project":"{p1}","title":"Split","tip":"{response_id}"}}"#),
            )
            .unwrap();
    })
    .await;
    b.sync_until(
        |d| {
            entry(d, "sessions", s2).map(|e| e["tip"].clone())
                == Some(serde_json::json!(response_id))
        },
        "B sees the moved tip",
    )
    .await;

    // ---- tombstone s2; history keeps serving ----
    a.stage(|doc| {
        doc.get_map("sessions")
            .insert(
                s2,
                format!(
                    r#"{{"project":"{p1}","title":"Split","tip":"{response_id}","deleted":true}}"#
                ),
            )
            .unwrap();
    })
    .await;
    b.sync_until(
        |d| entry(d, "sessions", s2).map(|e| e["deleted"].clone()) == Some(serde_json::json!(true)),
        "B sees the tombstone",
    )
    .await;
    let (status, blocks) = crud(addr, "GET", "/blocks", "").await;
    assert_eq!(status, 200);
    let blocks: serde_json::Value = serde_json::from_str(&blocks).unwrap();
    assert_eq!(
        blocks.as_array().unwrap().len(),
        2,
        "GET /blocks still serves the tombstoned session's full history"
    );

    drop(a);
    drop(b);
    server.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn placement_write_severs_and_persists_nothing() {
    let dir = TempDir::new().unwrap();
    let state = open_state(&dir, "unused").await;
    let (addr, server) = serve_on(&state).await;
    let mut a = Rep::join(addr).await;
    let mut b = Rep::join(addr).await;

    a.stage_open(|doc| {
        doc.get_movable_list("order")
            .push("not-an-opinion")
            .unwrap();
    })
    .await;
    a.expect_severed().await;

    // Nothing imported, persisted, or relayed: no block rows, no update
    // rows, and B's doc has never heard of the touch.
    assert!(
        state.store.history().await.unwrap().is_empty(),
        "no block rows"
    );
    let updates: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM loro_update")
        .fetch_one(state.store.pool())
        .await
        .unwrap();
    assert_eq!(
        updates, 0,
        "the severed frame's bytes must NEVER reach the append-only update log"
    );
    b.drain_quiet().await; // absence is only meaningful over bytes read
    assert!(
        order(&b.doc, "order").is_empty(),
        "the violating op never reaches the other peer"
    );

    // The server itself keeps serving: B's valid write still acks.
    let p = "01PROJECTBBBBBBBBBBBBBBBBBBB";
    b.stage(|doc| {
        doc.get_map("projects")
            .insert(p, format!(r#"{{"name":"B","path":"{ALPHA}/b"}}"#))
            .unwrap();
        doc.get_movable_list("projects_order").push(p).unwrap();
    })
    .await;
    b.sync_until(
        |d| entry(d, "projects", p).is_some(),
        "B still lands writes",
    )
    .await;

    drop(b);
    server.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn shape_failure_errs_with_4_and_keeps_the_connection_open() {
    let dir = TempDir::new().unwrap();
    let state = open_state(&dir, "unused").await;
    let (addr, server) = serve_on(&state).await;
    let mut a = Rep::join(addr).await;
    let mut b = Rep::join(addr).await;

    let bad = "01SESSIONBBBBBBBBBBBBBBBBB";
    a.stage_open(|doc| {
        // Missing the required `title` — a shape failure, not a container
        // violation: err-4, connection intact, nothing persisted or relayed.
        doc.get_map("sessions")
            .insert(bad, r#"{"project":"whatever","tip":null}"#)
            .unwrap();
        doc.get_movable_list("sessions_order").push(bad).unwrap();
    })
    .await;
    let (code, reason) = a.expect_err().await;
    assert_eq!(code, server::sync::ERR_OPINION_SCHEMA, "err-4: {reason}");
    assert!(
        reason.contains("`title`"),
        "the reason names the field: {reason}"
    );

    // B never saw the rejected entry — after importing everything the
    // server already queued for B (a negative assertion over unread
    // bytes proves nothing).
    b.drain_quiet().await;
    assert!(
        entry(&b.doc, "sessions", bad).is_none(),
        "err-4 relayed nothing"
    );

    // …and A's lane is fully alive: a corrected write lands.
    let good = "01SESSIONCCCCCCCCCCCCCCCCC";
    a.stage(|doc| {
        doc.get_map("sessions")
            .insert(good, r#"{"project":"whatever","title":"Good","tip":null}"#)
            .unwrap();
    })
    .await;
    a.sync_until(
        |d| entry(d, "sessions", good).is_some(),
        "corrected write acks",
    )
    .await;
    b.sync_until(
        |d| entry(d, "sessions", good).is_some(),
        "B sees the good entry",
    )
    .await;

    drop(a);
    drop(b);
    server.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn path_outside_the_settings_roots_is_rejected() {
    let dir = TempDir::new().unwrap();
    let state = open_state(&dir, "unused").await;
    let (addr, server) = serve_on(&state).await;
    let mut a = Rep::join(addr).await;

    a.stage_open(|doc| {
        doc.get_map("projects")
            .insert(
                "01PROJECTDDDDDDDDDDDDDDDDD",
                r#"{"name":"Escape","path":"/etc/passwd"}"#,
            )
            .unwrap();
    })
    .await;
    let (code, reason) = a.expect_err().await;
    assert_eq!(code, server::sync::ERR_OPINION_SCHEMA);
    assert!(
        reason.contains("/etc/passwd"),
        "the refusal names the offending path: {reason}"
    );

    drop(a);
    server.abort();
}
