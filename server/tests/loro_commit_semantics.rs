//! Load-bearing Loro commit/capture semantics the doc service depends on,
//! pinned against the vendored loro 1.19.1 / loro-internal 1.19.2 sources.
//! Findings (probed 2026-12-02 while building `server/src/doc.rs`):
//!
//! 1. The Rust facade has NO auto-commit API, and implicit per-op commits
//!    do NOT emit `subscribe_local_update` — only an explicit `doc.commit()`
//!    flushes them into one update event. `DocService::commit_with` exists
//!    around this fact.
//! 2. The capture sink must be the SAME allocation across a doc reload: the
//!    subscription writes into the Arc it was given, so re-minting the sink
//!    silently zeroes every later capture.

use loro::LoroDoc;
use std::sync::{Arc, Mutex};

fn subscribe(doc: &LoroDoc, sink: &Arc<Mutex<Vec<Vec<u8>>>>) -> loro::Subscription {
    let s = sink.clone();
    doc.subscribe_local_update(Box::new(move |b| {
        s.lock().unwrap().push(b.clone());
        true
    }))
}

#[test]
fn implicit_ops_capture_only_on_explicit_commit() {
    let sink: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let doc = LoroDoc::new(); // facade default: no auto-commit exists
    let _sub = subscribe(&doc, &sink);
    doc.get_movable_list("order").push("a").unwrap();
    doc.get_map("parents").insert("a", "").unwrap();
    assert!(
        sink.lock().unwrap().is_empty(),
        "implicit per-op commits must NOT emit local updates"
    );
    doc.commit();
    assert_eq!(
        sink.lock().unwrap().len(),
        1,
        "explicit commit must flush the pending ops as exactly ONE update"
    );
}

#[test]
fn reload_with_shared_sink_keeps_capturing() {
    let sink: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let doc1 = LoroDoc::new();
    let sub1 = subscribe(&doc1, &sink);
    doc1.get_movable_list("order").push("a").unwrap();
    doc1.commit();
    let log = vec![doc1.export(loro::ExportMode::all_updates()).unwrap()];

    // The service's reload sequence: replay into a fresh doc, subscribe the
    // SAME sink, only then drop the old subscription.
    let doc2 = LoroDoc::new();
    for u in &log {
        doc2.import(u).unwrap();
    }
    let _sub2 = subscribe(&doc2, &sink);
    sub1.unsubscribe();
    sink.lock().unwrap().clear();

    doc2.get_movable_list("order").push("c").unwrap();
    doc2.commit();
    assert_eq!(
        sink.lock().unwrap().len(),
        1,
        "capture must survive a doc reload onto the same sink"
    );
}
