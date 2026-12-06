//! Group-1 grounding spike (openspec/changes/walking-skeleton tasks 1.2 + 1.3).
//!
//! Proves, on the pinned loro release, the three load-bearing assumptions the
//! walking skeleton builds on:
//!
//! 1. `loro::LORO_VERSION` equals the recorded npm `loro-crdt` pair string
//!    exactly (design D5 version policy — handshake stamping depends on it).
//! 2. Binary doc updates captured through `subscribe_local_update` import into
//!    a second `LoroDoc` and converge (map + movable-list shape — the exact
//!    containers the server's global doc will hold; never LoroTree).
//! 3. `loro::awareness::EphemeralStore` round-trips across stores: delta apply,
//!    LWW ordering, `encode_all` snapshot, and `remove_outdated` expiry (D2).
//!
//! The captured byte fixtures land in `tests/fixtures/loro/` UNTRACKED (they
//! embed per-run identity bytes and ms timestamps — no run reproduces them):
//! task 7.2's cross-language guard (web/test/guard.test.ts) applies whatever
//! the last capture wrote, and CI orders this suite before the web tests, so
//! the guard always decodes bytes from the current locked `loro`. Running
//! this test regenerates them; a bare checkout needs `cargo test -p server
//! --test loro_spike` before the web guard can run.

use loro::awareness::EphemeralStore;
use loro::{ExportMode, LoroDoc, LoroValue, VersionVector};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const FIXTURE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/loro");

fn write_fixtures(prefix: &str, blobs: &[Vec<u8>]) {
    std::fs::create_dir_all(FIXTURE_DIR).unwrap();
    // Blocking advisory lock over the WHOLE rewrite: two overlapping runs
    // of this binary serialize. (Readers are NOT lock participants — they
    // get atomicity from the rename below.)
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(std::path::Path::new(FIXTURE_DIR).join(".fixtures.lock"))
        .unwrap();
    lock.lock().unwrap();
    // Each blob lands via a same-directory temp file renamed over its slot:
    // a rename is atomic, so a reader (the web lockstep guard reads these
    // WITHOUT taking this lock — it serializes Rust writers only) never
    // observes a truncated or half-written fixture at a name it expects.
    for (i, bytes) in blobs.iter().enumerate() {
        let target = std::path::Path::new(FIXTURE_DIR).join(format!("{prefix}{i:03}.bin"));
        let tmp = target.with_file_name(format!("{prefix}{i:03}.bin.tmp"));
        std::fs::write(&tmp, bytes).unwrap();
        std::fs::rename(&tmp, &target).unwrap();
    }
    // Then drop only slots BEYOND this run's count: a run that captures
    // fewer updates must not leave orphan NNN files, but names this run
    // just rewrote were never missing, so nothing to sweep for them.
    for entry in std::fs::read_dir(FIXTURE_DIR).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(prefix) && name.ends_with(".bin") {
            let stale = name[prefix.len()..name.len() - 4]
                .parse::<usize>()
                .is_ok_and(|n| n >= blobs.len());
            if stale {
                // NotFound tolerated: belt-and-braces for any sweep racing
                // the lock (the lock itself serializes the normal case).
                match std::fs::remove_file(entry.path()) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => panic!("fixture sweep failed: {e}"),
                }
            }
        }
    }
    lock.unlock().unwrap();
}

/// Task 1.2 (policy half): the server-side stamp the /ws handshake compares
/// against must be the identical string npm `loro-crdt` shipped as the pair
/// release — no prefix/suffix tolerance, no minor drift (design D5).
#[tokio::test]
async fn loro_version_equals_recorded_pair() {
    let pair =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../LORO_PAIR_VERSION"))
            .expect("recorded pair constant exists at repo root");
    assert_eq!(loro::LORO_VERSION, pair.trim(), "pair constant drift");
    // The npm release string verified 2026-12-02 (registry.npmjs.org
    // /loro-crdt/latest → loro-crdt-1.19.1.tgz).
    assert_eq!(loro::LORO_VERSION, "1.19.1");
}

/// Task 1.2: map + movable-list writes captured via `subscribe_local_update`
/// import into a second doc and converge; fixtures feed the 7.2 guard.
#[tokio::test]
async fn doc_updates_capture_import_and_converge() {
    let doc_a = LoroDoc::new();
    let captured: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = captured.clone();
    // Held for the whole scope: dropping the Subscription unsubscribes.
    let _sub = doc_a.subscribe_local_update(Box::new(move |bytes| {
        sink.lock().unwrap().push(bytes.clone());
        true
    }));

    // The server's doc shape (D3): branch ordering as a movable list of block
    // ids + map entries. No tree, ever.
    let meta = doc_a.get_map("meta");
    meta.insert("title", "walking skeleton").unwrap();
    meta.insert("trunk", "01JBLOCKPROMPT00000000000").unwrap();
    let order = doc_a.get_movable_list("order");
    order.insert(0, "01JBLOCKPROMPT00000000000").unwrap();
    order.insert(1, "01JBLOCKRESPONSE0000000000").unwrap();
    order.set(0, "01JBLOCKPROMPT0000000000G").unwrap();
    doc_a.commit();

    let updates = std::mem::take(&mut *captured.lock().unwrap());
    assert!(
        !updates.is_empty(),
        "subscribe_local_update must emit the committed updates"
    );

    // Import side: a fresh doc, one `import` per captured update — the same
    // call path the relay uses for peer/`update` frames, and the server's own
    // boot replay (3.3) will use per stored BLOB row.
    let doc_b = LoroDoc::new();
    for bytes in &updates {
        let status = doc_b.import(bytes).unwrap();
        // Pending ops are excluded from snapshots (memory: the server must
        // persist them or restart loses them) — the single-producer capture
        // here must never leave any pending.
        assert!(status.pending.is_none(), "spike imports must not pend");
    }
    assert_eq!(
        doc_b.get_deep_value(),
        doc_a.get_deep_value(),
        "map + movable-list must converge byte-shape"
    );
    assert_eq!(
        doc_b.state_frontiers().encode(),
        doc_a.state_frontiers().encode(),
        "state frontiers must match after import"
    );

    // The D6 `hello` version-vector leg: state → frontiers → vv → encode is
    // exactly what a peer sends, and ExportMode::updates(&decoded vv) is the
    // catch-up the server answers with. Round-trip it end to end against an
    // empty third doc (the empty-peer full-state case, spec realtime-sync).
    let vv_a = doc_a
        .frontiers_to_vv(&doc_a.state_frontiers())
        .expect("doc's own state frontiers must map to a vv");
    let hello_bytes = vv_a.encode();
    let peer_vv = VersionVector::decode(&hello_bytes).expect("D6 vv bytes decode");
    assert_eq!(peer_vv.encode(), hello_bytes, "vv bytes must round-trip");
    let doc_c = LoroDoc::new();
    // An empty peer: vv of nothing → export covers everything.
    let empty_peer = LoroDoc::new();
    let peer_vv_empty = empty_peer
        .frontiers_to_vv(&empty_peer.state_frontiers())
        .unwrap_or_default();
    let catch_up = doc_a
        .export(ExportMode::updates(&peer_vv_empty))
        .expect("all-updates export");
    doc_c.import(&catch_up).unwrap();
    assert_eq!(doc_c.get_deep_value(), doc_a.get_deep_value());

    // Gap case: C reconnects declaring its current state — export from A must
    // cover nothing new and the import is a convergent no-op. Decoded-from-
    // hello vv as the from-value: the exact server-side catch-up expression.
    let vv_c = doc_c.frontiers_to_vv(&doc_c.state_frontiers()).unwrap();
    let gap = doc_a.export(ExportMode::updates(&vv_c)).unwrap();
    doc_c.import(&gap).unwrap();
    assert_eq!(
        doc_c.state_frontiers().encode(),
        doc_a.state_frontiers().encode(),
        "no-op gap import must leave frontiers at A's"
    );
    assert_eq!(doc_c.get_deep_value(), doc_a.get_deep_value());

    write_fixtures("doc_update_", &updates);
}

/// Task 1.3: `EphemeralStore` round-trip — set/capture/apply, LWW ordering,
/// encode_all to a third store, remove_outdated expiry; fixtures feed 7.2.
#[tokio::test]
async fn ephemeral_store_round_trips() {
    // 60 s TTL per design D2 for the live store shape.
    let store_a = EphemeralStore::new(60_000);
    let captured: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = captured.clone();
    let _sub = store_a.subscribe_local_updates(Box::new(move |bytes| {
        sink.lock().unwrap().push(bytes.clone());
        true
    }));

    store_a.set("turn:01JBPROMPT00000000000000", "he");
    // Distinct timestamps for the LWW pair: the value is ms-stamped, so two
    // same-ms writes would tie on wall time and order by peer — the D2 re-emit
    // discipline in production (cumulative LWW) never relies on ties.
    tokio::time::sleep(Duration::from_millis(15)).await;
    store_a.set("turn:01JBPROMPT00000000000000", "hello");
    store_a.set("cursor:peer-2", "7");

    // Apply side: deltas in arrival order onto a second store.
    let deltas = std::mem::take(&mut *captured.lock().unwrap());
    assert!(!deltas.is_empty(), "set must emit local ephemeral updates");
    let store_b = EphemeralStore::new(60_000);
    for bytes in &deltas {
        store_b.apply(bytes).unwrap();
    }
    assert_eq!(
        store_b.get("turn:01JBPROMPT00000000000000"),
        Some(LoroValue::String("hello".into())),
        "LWW: latest cumulative value wins"
    );
    assert_eq!(
        store_b.get("cursor:peer-2"),
        Some(LoroValue::String("7".into()))
    );

    // Out-of-order arrival (any arrival order per spec turn-streaming):
    // replay the growth deltas onto a fresh store in reverse — the later-
    // timestamped cumulative value must still win.
    let store_shuffled = EphemeralStore::new(60_000);
    for bytes in deltas.iter().rev() {
        store_shuffled.apply(bytes).unwrap();
    }
    assert_eq!(
        store_shuffled.get("turn:01JBPROMPT00000000000000"),
        Some(LoroValue::String("hello".into())),
        "LWW must be arrival-order independent"
    );

    // encode_all snapshot onto a third store (mid-stream joiner path, D2).
    let snapshot = store_a.encode_all();
    let store_c = EphemeralStore::new(60_000);
    store_c.apply(&snapshot).unwrap();
    assert_eq!(
        store_c.get_all_states(),
        store_a.get_all_states(),
        "encode_all snapshot must carry every live entry"
    );

    // delete fans out as a removal delta: B stops seeing the key.
    //
    // SPIKE FINDING (deviation from the docs' plain "LWW" claim, feeds D2):
    // timestamps are raw system millis with NO monotonic bump. Two ops in the
    // SAME millisecond tie, and `apply` keeps the EXISTING entry on a tie —
    // so a delete issued in the set's millisecond silently loses at the peer
    // (verified: without the sleep below B keeps "7"). Production consequence:
    // the 5.2 commit-time key clear must never be trusted to beat a same-ms
    // set; the 60 s TTL is the real backstop for that race.
    let before = captured.lock().unwrap().len();
    tokio::time::sleep(Duration::from_millis(15)).await;
    store_a.delete("cursor:peer-2");
    let after_delete = captured.lock().unwrap().clone();
    assert!(after_delete.len() > before, "delete must emit a delta");
    for bytes in &after_delete[before..] {
        store_b.apply(bytes).unwrap();
    }
    assert_eq!(store_b.get("cursor:peer-2"), None, "removal must apply");

    // remove_outdated expiry (Rust has no auto-expiry timer — the 5.1 server
    // timer stands in for it): a short-TTL store purges after its timeout.
    let short = EphemeralStore::new(30);
    short.set("turn:doomed", "text");
    tokio::time::sleep(Duration::from_millis(80)).await;
    short.remove_outdated();
    assert_eq!(short.get("turn:doomed"), None, "expired entry purged");
    assert!(short.keys().is_empty(), "expired key removed from index");

    write_fixtures("ephemeral_delta_", &deltas);
    write_fixtures("ephemeral_all", &[snapshot]);
}
