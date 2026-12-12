//! Opinion-lane verdict matrix (sessions change, task 2.3): every gate
//! outcome exercised at the doc-service surface (fast, deterministic),
//! plus the per-connection rate bound at the ws surface. The gate contract
//! under test (design D2/D3/D6): container violations and poison imports
//! SEVER with nothing persisted or relayed; a benign full resend is INERT;
//! shape failures answer err-4 with the connection intact; passing frames
//! apply live, persist one block-less `loro_update` row, and relay to
//! every peer INCLUDING the author (the echo is the commit ack).

use futures_util::{SinkExt, StreamExt};
use loro::{LoroDoc, LoroValue};
use server::doc::{DocService, OpinionVerdict, SyncFrame};
use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ProjectsSettings, ServerSettings,
    Settings,
};
use server::store::BlockStore;
use std::sync::Arc;
use tempfile::TempDir;

const ALPHA: &str = "/projects/alpha";
const BETA: &str = "/projects/beta";
/// Mirror of the private lane bounds (doc.rs); a drift here is a drift in
/// the spec constant, which the bound tests below exist to catch.
const FRAME_MAX: usize = 1024 * 1024;
const ENTRY_MAX: usize = 64 * 1024;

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
            roots: vec![ALPHA.into(), BETA.into()],
        },
    }
}

async fn open_store(dir: &TempDir) -> Arc<BlockStore> {
    Arc::new(
        BlockStore::open(&settings(&dir.path().join("lane.db")))
            .await
            .unwrap(),
    )
}

/// Boot a service with the [projects] roots the serve command threads;
/// the store handle comes back too for the row-count assertions.
async fn service(dir: &TempDir) -> (DocService, Arc<BlockStore>) {
    let store = open_store(dir).await;
    let mut svc = DocService::open(store.clone()).await.unwrap();
    svc.with_project_roots(vec![ALPHA.into(), BETA.into()]);
    (svc, store)
}

/// A disposable replica: stage writes on a fork, export since the synced
/// doc's VV — the exact client-side shape of the staging lane. The doc
/// advances ONLY on the ack echo: a rejected frame's bytes must never
/// enter the synced doc, or the next stage would depend on an op the
/// server never applied (#478).
struct Rep {
    doc: LoroDoc,
}

impl Rep {
    fn new() -> Rep {
        Rep {
            doc: LoroDoc::new(),
        }
    }

    fn stage(&self, write: impl FnOnce(&LoroDoc)) -> Vec<u8> {
        self.stage_tracking(write).0
    }

    /// Stage, export, and report the staging frontiers — the ack
    /// watermark the web lane tracks (design D4).
    fn stage_tracking(&self, write: impl FnOnce(&LoroDoc)) -> (Vec<u8>, Vec<loro::ID>) {
        let floor = self
            .doc
            .frontiers_to_vv(&self.doc.state_frontiers())
            .unwrap_or_default();
        let staging = self.doc.fork();
        write(&staging);
        let want: Vec<loro::ID> = staging.state_frontiers().iter().collect();
        let bytes = staging
            .export(loro::ExportMode::updates(&floor))
            .expect("staged export");
        (bytes, want)
    }

    /// The author's view after the ack: fold the relayed echo back in.
    ///
    /// Tolerates a zero-effect import (all ops already known): the
    /// server's relay is global, so a peer whose doc already covers
    /// the shipped state — e.g. it pulled a peer's frames into its
    /// STAGED doc for a crafted overlap — legitimately sees a null
    /// echo. Import failure remains a genuine bug and must panic.
    fn ack(&mut self, bytes: &[u8]) {
        match self.doc.import(bytes) {
            Ok(status) => assert!(
                status.pending.is_none(),
                "echo left pending ops: {status:?}"
            ),
            // Measured Loro 1.19.1 shape: an update that carries no
            // new ops exports as an empty blob, and `import` reports
            // it as a decode failure ("Invalid magic bytes") rather
            // than a benign no-op status. The server's relay is
            // global, so a peer whose doc already covers the shipped
            // state — e.g. it pulled a peer's frames into its STAGED
            // doc for a crafted overlap — legitimately receives such
            // an echo. Only this exact empty-blob shape is tolerated;
            // any other Err (truncated bytes, rollback) still panics.
            Err(e) => {
                assert!(
                    bytes.is_empty() && e.to_string().contains("magic bytes"),
                    "echo import failed: {e} ({} bytes)",
                    bytes.len()
                );
            }
        }
    }
}

fn insert_session<'a>(id: &'a str, body: &'a str) -> impl FnOnce(&LoroDoc) + 'a {
    move |doc: &LoroDoc| {
        doc.get_map("sessions").insert(id, body).unwrap();
    }
}

fn project_json(name: &str, path: &str) -> String {
    format!(
        "{{\"name\":{},\"path\":{}}}",
        serde_json::to_string(name).unwrap(),
        serde_json::to_string(path).unwrap()
    )
}

/// A valid session entry in the web codec's exact wire shape (D3): keys
/// `project`/`title`/`tip`; the referenced project deliberately dangles
/// — the gate is existence-blind for refs (D3).
fn session_body(title: &str) -> String {
    format!(
        "{{\"project\":\"01PARENT000000000000000000\",\"title\":{},\"tip\":null}}",
        serde_json::to_string(title).unwrap()
    )
}

fn insert_project<'a>(id: &'a str, title: &'a str, path: &'a str) -> impl FnOnce(&LoroDoc) + 'a {
    move |doc: &LoroDoc| {
        doc.get_map("projects")
            .insert(id, project_json(title, path).as_str())
            .unwrap();
    }
}

async fn update_rows(store: &BlockStore) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM loro_update")
        .fetch_one(store.pool())
        .await
        .unwrap()
}

async fn block_rows(store: &BlockStore) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM block")
        .fetch_one(store.pool())
        .await
        .unwrap()
}

/// Read a root's deep value without materializing an absent container
/// (`get_map` would CREATE one — the exact trap the lane gate avoids).
fn deep_root(doc: &LoroDoc, name: &str) -> Option<LoroValue> {
    let LoroValue::Map(roots) = doc.get_deep_value() else {
        panic!("deep value is not a map of roots");
    };
    roots.get(name).cloned()
}

/// A key's text inside a root container's deep value, without
/// materializing anything (`get_map` would CREATE an absent container).
fn root_text(doc: &LoroDoc, root: &str, key: &str) -> Option<String> {
    deep_root(doc, root).and_then(|v| match v {
        LoroValue::Map(m) => m
            .get(key)
            .and_then(|x| x.as_string().map(|s| s.to_string())),
        _ => None,
    })
}

fn deep_entry(doc: &LoroDoc, map: &str, id: &str) -> Option<serde_json::Value> {
    let LoroValue::Map(entries) = deep_root(doc, map)? else {
        return None;
    };
    let LoroValue::String(text) = entries.get(id)? else {
        return None;
    };
    serde_json::from_str(text.as_str()).ok()
}

/// Collect the Update frames a subscriber saw since the last drain.
fn drain_updates(rx: &mut tokio::sync::broadcast::Receiver<SyncFrame>) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        if let SyncFrame::Update(bytes) = frame {
            out.push(bytes.to_vec());
        }
    }
    out
}

fn reason(v: &OpinionVerdict) -> &str {
    match v {
        OpinionVerdict::Rejected(r) | OpinionVerdict::Sever(r) | OpinionVerdict::Failed(r) => r,
        OpinionVerdict::Clean | OpinionVerdict::Applied | OpinionVerdict::Inert => "",
    }
}

// ---------------------------------------------------------------- severals

#[tokio::test]
async fn content_write_severs_with_nothing_applied_or_persisted() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let mut rx = svc.subscribe_frames();
    let rep = Rep::new();
    let frame = rep.stage(|doc| {
        doc.get_movable_list("order")
            .push("not-an-opinion")
            .unwrap();
    });
    let v = svc.apply_opinion_frame(&frame).await;
    assert!(matches!(v, OpinionVerdict::Sever(_)), "got {v:?}");
    assert!(reason(&v).contains("order"), "{}", reason(&v));
    assert_eq!(update_rows(&store).await, 0);
    assert_eq!(block_rows(&store).await, 0);
    assert!(drain_updates(&mut rx).is_empty(), "nothing relayed");
    assert!(deep_root(&svc.doc(), "order").is_none_or(|v| matches!(
        v,
        LoroValue::List(l) if l.is_empty()
    )));
}

#[tokio::test]
async fn mixed_frame_severs_whole() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let mut rx = svc.subscribe_frames();
    let rep = Rep::new();
    // One frame: a legal session entry AND an order-list (placement) push.
    let frame = rep.stage(|doc| {
        doc.get_map("sessions")
            .insert("01SESSIONMIXEDAAAAAAAAAAA", session_body("Mix").as_str())
            .unwrap();
        doc.get_movable_list("order").push("smuggled").unwrap();
    });
    // Atomicity witness: the WHOLE live document must be byte-stable
    // across a sever — frontiers and every container the frame touched.
    let before = svc.doc().state_frontiers();
    assert!(matches!(
        svc.apply_opinion_frame(&frame).await,
        OpinionVerdict::Sever(_)
    ));
    assert_eq!(
        svc.doc().state_frontiers(),
        before,
        "a severed frame mutated the live doc"
    );
    // SEVERED WHOLE: the opinion half must not have landed either.
    assert!(deep_entry(&svc.doc(), "sessions", "01SESSIONMIXEDAAAAAAAAAAA").is_none());
    assert!(deep_root(&svc.doc(), "order").is_none_or(|v| matches!(
        v,
        LoroValue::List(l) if l.is_empty()
    )));
    assert_eq!(update_rows(&store).await, 0);
    assert!(drain_updates(&mut rx).is_empty());
}

/// A frame may not smuggle a wrong-KIND twin of a lane name past the
/// observer: Loro roots are keyed by (name, ContainerType), so `projects`
/// can hold a Map and a List at once. The observer records identities and
/// checks every one — deduping by name alone would let the allowed kind
/// mask the twin when its diff is processed first, persisting an off-kind
/// root into the append-only log. Contract: ALWAYS a sever, either order.
#[tokio::test]
async fn same_name_wrong_kind_twin_severs() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let mut rx = svc.subscribe_frames();
    let rep = Rep::new();
    let frame = rep.stage(|doc| {
        doc.get_map("projects")
            .insert(
                "01PROJECTTWINAAAAAAAAAAAAA",
                project_json("Twin", "/srv/work/p").as_str(),
            )
            .unwrap();
        // Same root NAME, wrong container kind (Text is not Map).
        doc.get_text("projects").insert(0, "x").unwrap();
    });
    let v = svc.apply_opinion_frame(&frame).await;
    assert!(matches!(v, OpinionVerdict::Sever(_)), "got {v:?}");
    assert!(
        reason(&v).contains("wrong type") && reason(&v).contains("projects"),
        "{}",
        reason(&v)
    );
    // Whole-frame sever: neither half persists, nothing relays.
    assert_eq!(update_rows(&store).await, 0);
    assert!(drain_updates(&mut rx).is_empty());
    assert!(deep_entry(&svc.doc(), "projects", "01PROJECTTWINAAAAAAAAAAAAA").is_none());
}

/// Round-2 attack on the container gate: a peer op targets an off-lane
/// root while leaving the root's final VALUE unchanged — a set+delete
/// of the same key. A gate comparing root values alone would sail
/// through: the root ends exactly as it began. The gate also enumerates
/// the root INVENTORY before/after the speculative import: the net-zero
/// pair materializes the `viewport` root — an inventory change no value
/// comparison sees — and a root outside the four lane names is a
/// container violation: SEVER. (Observed, and relied on by the sibling
/// test below: the map INSERTION event fires even when a later op in
/// the same batch deletes the key — deletions are the suppressed
/// diffs — so the touch channel reports `viewport` here too.)
#[tokio::test]
async fn net_zero_off_lane_ops_still_sever() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let mut rx = svc.subscribe_frames();
    let rep = Rep::new();
    let frame = rep.stage(|doc| {
        doc.get_map("sessions")
            .insert(
                "01SESSIONSMUGGLEAAAAAAAAA",
                session_body("Smuggle").as_str(),
            )
            .unwrap();
        // Off-lane change whose VALUE nets to zero: set then delete the
        // same key. The root's final value is exactly its starting
        // value — what the inventory additionally sees is that the root
        // now EXISTS at all (its materialization rode the import).
        let vp = doc.get_map("viewport");
        vp.insert("cursor", 1).unwrap();
        vp.delete("cursor").unwrap();
    });
    // Byte-level proof the off-lane ops are IN the exported frame —
    // import-only, no accessor: `try_get_map` on a doc can materialize
    // an absent root, so it proves nothing about the bytes. A PRISTINE
    // doc importing the frame registers `viewport` from ops alone; a
    // root with no ops in the frame cannot appear in its deep value.
    let probe = LoroDoc::new();
    probe.import(&frame).unwrap();
    let probe_roots: Vec<String> = match probe.get_deep_value() {
        LoroValue::Map(m) => m.unwrap().into_keys().collect(),
        _ => Vec::new(),
    };
    assert!(
        probe_roots.iter().any(|r| r == "viewport"),
        "the frame bytes must carry the viewport ops: {probe_roots:?}"
    );
    let frontiers_before = svc.doc().state_frontiers();
    let v = svc.apply_opinion_frame(&frame).await;
    assert!(matches!(v, OpinionVerdict::Sever(_)), "got {v:?}");
    assert!(reason(&v).contains("viewport"), "{}", reason(&v));
    // Whole-frame sever: nothing persisted, nothing relayed, the
    // smuggled opinion half absent exactly like the visible twin case.
    // Atomicity under a partial-apply regression: applying only the
    // viewport pair would move the doc's frontiers even though the map
    // VALUE nets back to its start — frontiers see ops the value folds.
    assert_eq!(
        svc.doc().state_frontiers(),
        frontiers_before,
        "a severed frame advanced the live doc"
    );
    assert_eq!(update_rows(&store).await, 0);
    assert!(drain_updates(&mut rx).is_empty());
    assert!(deep_entry(&svc.doc(), "sessions", "01SESSIONSMUGGLEAAAAAAAAA").is_none());
}

/// Round-8, re-scoped by PR #21 round 19 (Minor): a VISIBLE off-lane
/// write smuggled in an otherwise-valid mixed frame severs the whole
/// frame with zero side effects. This fixture's fold makes the
/// CLIENT's smuggle the winner (the probe pins the measured tiebreak
/// with both peer ids fixed), so what is proven here is the visible
/// smuggle: the recorded op reaches the live value and the gate's
/// off-lane observation reports it. Whether the diff channel reports
/// an op whose value the SAME import's fold ERASES is a different
/// question, pinned by `race_fold_erased_offlane_smuggle...`, not
/// this test; a pure-LANE merge loser — nothing visible to report —
/// is pinned tolerated by `concurrent_rename_loser...` (#581).
#[tokio::test]
async fn race_folded_offlane_smuggle_severs_whole_frame() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let mut rx = svc.subscribe_frames();
    // Deterministic fold: both peer ids are pinned (server here, the
    // client's staging fork inside the stage closure — `fork` mints a
    // fresh peer), so the LWW fold on `parents` resolves identically on
    // every run. Measured outcome in the probe below: the CLIENT's
    // concurrent write wins the tiebreak here, so the smuggle is the
    // WINNER and severs (PR #21 round 20, thread 4843202426: this test
    // only pins the fold-WINNING direction — when the fold ERASES the
    // off-lane insert both channels go silent and the frame proceeds,
    // pinned by the erased twin below; fold direction is not
    // gate-independent).
    svc.doc().set_peer_id(u64::MAX - 1).unwrap();
    let seed = "block-seed-000000000000aa";
    // Server side: an initial value, then the holder op — both under
    // the server's peer id. The initial insert is committed explicitly
    // (the facade auto-commits on export/import but NOT on a bare
    // local insert) so the client's fork inherits a counter watermark;
    // the server then advances the key with the holder op the smuggle
    // will race concurrently.
    svc.doc().get_map("parents").insert(seed, "base").unwrap();
    svc.doc().get_map("parents").insert(seed, "winner").unwrap();
    svc.doc().commit();
    let client = Rep::new();
    client
        .doc
        .import(
            &svc.doc()
                .export(loro::ExportMode::updates(&Default::default()))
                .unwrap(),
        )
        .unwrap();
    svc.doc()
        .get_map("parents")
        .insert(seed, "holder-value")
        .unwrap();
    let (frame, want) = client.stage_tracking(|doc| {
        doc.set_peer_id(1).unwrap();
        doc.get_map("sessions")
            .insert("01SESSIONLOSERAAAAAAAAAAAA", session_body("Loser").as_str())
            .unwrap();
        doc.get_map("parents")
            .insert(seed, "smuggled-value")
            .unwrap();
    });
    // The smuggle WINS this fixture's fold (measured: with both peer
    // ids pinned the concurrent client write takes the tiebreak — the
    // probe below pins the value), so its recorded op reaches the
    // live `parents` value: a visible off-lane write, which the gate
    // severs whole-frame with zero side effects. The erased variant —
    // an off-lane op the same import's fold loses — is pinned by
    // `race_fold_erased_offlane_smuggle...`.
    // Disposable-fork probe (review round 9): the frame's bytes on a
    // replica of the holder state IMPORT COMPLETELY — no pending — the
    // lane half changes, and the off-lane write is present in the
    // merged value. This pins that the severed frame is a fully-applied
    // frame with the off-lane op really there and really folded into
    // the state, so the reason naming `parents` below cannot be a
    // mis-attribution.
    //
    // Measured fold with both peer ids pinned (server u64::MAX-1 with
    // the holder op, client staging fork peer 1): the CLIENT's write
    // wins — parents ends at the smuggled value. The tiebreak is not
    // higher-peer-wins as an earlier comment here guessed; what the
    // gate needs is not a particular fold winner but that the off-lane
    // op is applied and observable, which this probe pins exactly.
    let probe = LoroDoc::new();
    probe
        .import(
            &svc.doc()
                .export(loro::ExportMode::updates(&Default::default()))
                .unwrap(),
        )
        .unwrap();
    let status = probe.import(&frame).unwrap();
    assert!(
        status.pending.is_none(),
        "both staged ops must import fully: {status:?}"
    );
    // Op COUNT, not just absence of pending (review round 10): success
    // must span exactly the two staged ops on the staging peer — the
    // smuggle op is proven imported, so the sever reason naming
    // `parents` is judged against a frame whose off-lane op is there.
    // Every emitted op (staging frontiers) inside the imported span —
    // spans are contiguous from the peer's first imported op, so this
    // proves EVERY op the frame carried imported, smuggle op included
    // (review round 10: op counts, not just absence of pending).
    for id in &want {
        let span = status
            .success
            .get(&id.peer)
            .unwrap_or_else(|| panic!("emitted op {id:?} not in success: {status:?}"));
        assert!(
            span.0 <= id.counter && id.counter < span.1,
            "emitted op {id:?} outside imported span {span:?}",
        );
    }
    assert_eq!(
        root_text(&probe, "parents", seed).as_deref(),
        Some("smuggled-value"),
        "measured fold (pinned peer ids): the concurrent client write \
         wins, so the smuggle's op reaches the live value — a flip \
         here changes this fixture's smuggle observability, not the \
         gate's posture toward a visible off-lane write",
    );
    assert_eq!(
        root_text(&probe, "sessions", "01SESSIONLOSERAAAAAAAAAAAA").as_deref(),
        Some(session_body("Loser").as_str()),
        "the lane half must change on the probe",
    );
    let parents_before = deep_root(&svc.doc(), "parents");
    let frontiers_before = svc.doc().state_frontiers();
    let v = svc.apply_opinion_frame(&frame).await;
    assert!(matches!(v, OpinionVerdict::Sever(_)), "got {v:?}");
    assert!(reason(&v).contains("parents"), "{}", reason(&v));
    assert_eq!(deep_root(&svc.doc(), "parents"), parents_before);
    assert_eq!(
        svc.doc().state_frontiers(),
        frontiers_before,
        "a severed frame advanced the live doc"
    );
    assert_eq!(update_rows(&store).await, 0, "severed bytes never persist");
    assert!(drain_updates(&mut rx).is_empty(), "nothing relayed");
    assert!(
        deep_entry(&svc.doc(), "sessions", "01SESSIONLOSERAAAAAAAAAAAA").is_none(),
        "the lane half of a severed frame lands nowhere"
    );
}

/// PR #21 round 19 (Minor): the erased-op coverage that
/// `race_folded_offlane_smuggle...` CANNOT provide — there the smuggle
/// WINS its fold, so its value is visible and the sever there proves
/// nothing about ops the fold ERASES. Here the holder op carries a
/// strictly higher Lamport counter (an extra holder-side commit between
/// fork and holder write), so the fold provably keeps the holder value
/// and the smuggle op survives only as a recorded insert whose value
/// never took effect — the probe pins both. MEASURED POSTURE (this run):
/// the gate returns Applied. The diff-event channel fires for ops whose
/// value takes effect at the import's checkout (winning inserts, transient
/// net-zero inserts) and NOT for an insert the fold erased; the deep-value
/// channel is stationary (the holder's value holds). So a fold-erased
/// off-lane insert is the gate's OBSERVATION CEILING — invisible on every
/// public surface, exactly the same tolerated class as lane merge losers
/// (#581: severing a fully-applied frame would pend the author's causal
/// chain) and same-value re-sets: zero effect at merge time, and any
/// later surfacing of the recorded value is bounded by the op's own
/// Lamport rank, which this fixture's holder already dominates. The
/// assertion pins the tolerance; if a Loro upgrade starts reporting
/// erased ops the verdict flips to Sever and this assert fails first.
#[tokio::test]
async fn race_fold_erased_offlane_smuggle_verdict_matches_observation() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let mut rx = svc.subscribe_frames();
    svc.doc().set_peer_id(u64::MAX - 1).unwrap();
    let seed = "block-seed-000000000000aa";
    svc.doc().get_map("parents").insert(seed, "base").unwrap();
    svc.doc().commit();
    let client = Rep::new();
    client
        .doc
        .import(
            &svc.doc()
                .export(loro::ExportMode::updates(&Default::default()))
                .unwrap(),
        )
        .unwrap();
    // One extra holder-side commit, THEN the holder write: the holder
    // op's counter strictly exceeds the smuggle's, so the fold winner
    // is counter-determined, not peer-id-determined.
    svc.doc()
        .get_map("parents")
        .insert("01SESSIONHOLDERDUMMYAAAAAA", "tick")
        .unwrap();
    svc.doc().commit();
    svc.doc()
        .get_map("parents")
        .insert(seed, "holder-value")
        .unwrap();
    svc.doc().commit();
    let (frame, want) = client.stage_tracking(|doc| {
        doc.set_peer_id(1).unwrap();
        doc.get_map("sessions")
            .insert(
                "01SESSIONERASEDTWINAAAAAAA",
                session_body("Erased").as_str(),
            )
            .unwrap();
        doc.get_map("parents")
            .insert(seed, "smuggled-value")
            .unwrap();
    });
    // Fold probe: the smuggle imports fully but LOSES — the live value
    // stays the holder's, and the smuggle op exists only as a recorded
    // (erased) insert.
    let probe = LoroDoc::new();
    probe
        .import(
            &svc.doc()
                .export(loro::ExportMode::updates(&Default::default()))
                .unwrap(),
        )
        .unwrap();
    let status = probe.import(&frame).unwrap();
    assert!(status.pending.is_none(), "both ops must import: {status:?}");
    for id in &want {
        let span = status
            .success
            .get(&id.peer)
            .unwrap_or_else(|| panic!("emitted op {id:?} not in success: {status:?}"));
        assert!(
            span.0 <= id.counter && id.counter < span.1,
            "emitted op {id:?} outside imported span {span:?}",
        );
    }
    assert_eq!(
        root_text(&probe, "parents", seed).as_deref(),
        Some("holder-value"),
        "the holder op's strictly higher counter must win the fold",
    );
    assert_eq!(
        root_text(&probe, "sessions", "01SESSIONERASEDTWINAAAAAAA").as_deref(),
        Some(session_body("Erased").as_str()),
        "the lane half applies on the probe",
    );
    let parents_before = deep_root(&svc.doc(), "parents");
    let frontiers_before = svc.doc().state_frontiers();
    let v = svc.apply_opinion_frame(&frame).await;
    // MEASURED (PR #21 round 19): Applied — fold-erased off-lane inserts
    // are the observation ceiling, tolerated. The frame imports fully on
    // the live doc (the fold erases its parents op exactly as the probe
    // showed), persists as a block-less row, and relays — the same
    // posture the spec mandates for lane merge losers (#581), because
    // severing a fully-applied frame would pend the author's chain under
    // Loro's pending semantics.
    assert!(
        matches!(v, OpinionVerdict::Applied),
        "measured Loro 1.19.1 posture for a fold-erased off-lane smuggle \
         is tolerated Applied (the class shares the public surface with \
         lane losers #581 and same-value re-sets); got {v:?}",
    );
    assert_eq!(update_rows(&store).await, 1, "the frame persists");
    assert_eq!(block_rows(&store).await, 0);
    assert!(
        deep_entry(&svc.doc(), "sessions", "01SESSIONERASEDTWINAAAAAAA").is_some(),
        "an applied frame's lane half lands on the live doc",
    );
    assert_eq!(
        root_text(&svc.doc(), "parents", seed).as_deref(),
        Some("holder-value"),
        "the fold keeps the holder's value — the smuggle changed nothing live",
    );
    assert_eq!(
        deep_root(&svc.doc(), "parents"),
        parents_before,
        "root value-stable"
    );
    assert_ne!(
        svc.doc().state_frontiers(),
        frontiers_before,
        "an applied frame advances the live doc (the erased op is still \
         recorded — persistence, not invisibility, is the tolerance)"
    );
    let got = drain_updates(&mut rx);
    assert_eq!(
        got.len(),
        1,
        "the tolerated frame relays like any applied one"
    );
    assert_eq!(got[0], frame[..], "relay is byte-exact");
}

/// PR #21 round-10 (thread 681/963): the reviewer's requested probe — a
/// mixed frame whose off-lane write CONCURRENTLY writes the SAME VALUE
/// the holder already wrote, so the root's value provably does not move.
/// MEASURED VERDICT: `Applied` — persisted and relayed, exactly the
/// spec's posture for a fully-applied update whose ops change nothing
/// visible (the merge-loser policy from round 8: the schema-valid half
/// must persist; dropping ops pends the author's causal chain). This is
/// NOT a detection gap worth severing over (PR #21 round 20, thread
/// 4843202426, corrected): a fold-ERASED off-lane write is invisible to
/// BOTH gate channels too — the diff channel reports delta events and
/// an erased op leaves none, and the deep-value channel compares final
/// values the fold restored. Round 19's claim that the diff reports
/// erased ops was measured false by `race_fold_erased_offlane_smuggle
/// ...`, which pins the ERASED verdict as `Applied` — the same tolerated
/// class as this same-value smuggle, with the same loser-ranking
/// residual. What DOES fire a channel: different value that WINS
/// (`race_folded...` — delta visible and value delta confirms) and the
/// value-erasing PAIR (`net_zero...` — the insert op fires the diff).
/// A same-value smuggle cannot move off-lane state beyond what it
/// already was: the probe pins the imported span (both ops), the root
/// value at the holder's, and the live doc + fleet end byte-identical
/// to the no-smuggle fold either way — INCLUDING the replica built
/// from the base state without the holder write (round-11: the op's
/// zero effect is stated AGAINST THE MERGE TARGET — the value it
/// writes is one the log already accepted, so its persisted record
/// behaves exactly like a lane loser's; a later fold can still rank
/// that recorded value, bounded by its Lamport, as a loser's can; the
/// spaced third-write witness pins fold equality with the record-free
/// history hold in EVERY causal order, and there the smuggled op WINS
/// its fold): its value is the holder's literal, so the deep value
/// equals the live doc's either way.
///
/// Round 10 measured WHY no gate channel can reach this class on Loro
/// 1.19.1's facade (the pre-cleared-fork probe was built and ran): a
/// probe fork whose off-lane keys are deleted or sentinel-overwritten
/// commits those local ops at the doc's CURRENT frontier — strictly
/// later lamports than the smuggled op — so the fold erases the smuggled
/// op from the probe's outcome too: the diff channel (delta events, per
/// the round-19 design) records nothing for an op the fold erased, and
/// the deep-value channel's before/after comparison sees an unchanged
/// value (the `race_folded` sever fires because that
/// frame's smuggled op WINS its fold — measured, its probe ends on the
/// smuggled value). Op-level targets are `pub(crate)` inside
/// loro-internal, and `ImportStatus.success` carries peer spans only —
/// no container attribution. Severing this class needs an upstream
/// op-inspection surface, not a gate rework: the fold-erased op is
/// zero-effect at merge time and keeps a persisted lane loser's
/// (lamport, peer) rank against later concurrent folds.
#[tokio::test]
async fn same_value_offlane_smuggle_is_zero_effect_at_merge_and_merges_like_a_loser() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let mut rx = svc.subscribe_frames();
    let seed = "block-seed-000000000000aa";
    // Server places the seed edge and the client forks while it reads
    // `base`; the holder write then lands, and the author — never
    // seeing it — writes the SAME value concurrently.
    svc.doc().get_movable_list("order").push(seed).unwrap();
    svc.doc().get_map("parents").insert(seed, "base").unwrap();
    svc.doc().commit();
    let client = Rep::new();
    client
        .doc
        .import(
            &svc.doc()
                .export(loro::ExportMode::updates(&Default::default()))
                .unwrap(),
        )
        .unwrap();
    svc.doc()
        .get_map("parents")
        .insert(seed, "holder-value")
        .unwrap();
    svc.doc().commit();
    let (frame, want) = client.stage_tracking(|doc| {
        doc.set_peer_id(1).unwrap();
        doc.get_map("sessions")
            .insert("01SESSIONTWINAAAAAAAAAAAAA", session_body("Twin").as_str())
            .unwrap();
        doc.get_map("parents").insert(seed, "holder-value").unwrap();
    });
    // Replica probe of the holder state: both ops import (span coverage
    // of every emitted op — op counts, not just absence of pending),
    // and the parents value is EXACTLY the holder value: the off-lane
    // write is zero-effect against the state it merges into.
    let probe = LoroDoc::new();
    probe
        .import(
            &svc.doc()
                .export(loro::ExportMode::updates(&Default::default()))
                .unwrap(),
        )
        .unwrap();
    let status = probe.import(&frame).unwrap();
    assert!(status.pending.is_none(), "both ops must import: {status:?}");
    for id in &want {
        let span = status
            .success
            .get(&id.peer)
            .unwrap_or_else(|| panic!("emitted op {id:?} not in success: {status:?}"));
        assert!(
            span.0 <= id.counter && id.counter < span.1,
            "emitted op {id:?} outside imported span {span:?}",
        );
    }
    assert_eq!(
        root_text(&probe, "parents", seed).as_deref(),
        Some("holder-value"),
        "same-value concurrent write: the root must not move",
    );
    assert_eq!(
        root_text(&probe, "sessions", "01SESSIONTWINAAAAAAAAAAAAA").as_deref(),
        Some(session_body("Twin").as_str()),
        "the lane half lands on the probe",
    );
    let parents_before = deep_root(&svc.doc(), "parents");
    let order_before = deep_root(&svc.doc(), "order");
    let v = svc.apply_opinion_frame(&frame).await;
    assert!(matches!(v, OpinionVerdict::Applied), "got {v:?}");
    // The off-lane half changed NOTHING: the placement root stays at
    // the holder value byte-for-byte, the order list untouched — the
    // smuggled op rides the log but moves no state. The lane half
    // applied, persisted one row, and relayed to every peer incl. the
    // author (the merge-loser posture; a drop here would pend the
    // author's next frame, the round-8 lesson).
    assert_eq!(deep_root(&svc.doc(), "parents"), parents_before);
    assert_eq!(deep_root(&svc.doc(), "order"), order_before);
    assert_eq!(
        root_text(&svc.doc(), "sessions", "01SESSIONTWINAAAAAAAAAAAAA").as_deref(),
        Some(session_body("Twin").as_str()),
    );
    assert_eq!(update_rows(&store).await, 1, "fully-applied frame persists");
    let relayed = drain_updates(&mut rx);
    assert!(!relayed.is_empty(), "the applied frame relays");
    // Fleet convergence: a replica that takes the catch-up fold and one
    // that takes the smuggle both end at the holder value — the op
    // cannot outlive its zero effect at merge time.
    let late = LoroDoc::new();
    late.import(
        &svc.doc()
            .export(loro::ExportMode::updates(&Default::default()))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        root_text(&late, "parents", seed).as_deref(),
        Some("holder-value"),
    );
    // The other causal order (round 11, thread 4827795717): a replica
    // holding the base WITHOUT the holder write — here the smuggled op
    // WINS the fold (nothing concurrent), and zero effect means its value
    // equals the holder's content exactly, so the replica's deep values
    // match the live doc root-for-root. The staged client replica is
    // itself that base-only state (the staging fork carries the frame's
    // ops, `client.doc` does not).
    let base_only = LoroDoc::new();
    base_only
        .import(
            &client
                .doc
                .export(loro::ExportMode::StateOnly(None))
                .unwrap(),
        )
        .unwrap();
    let status = base_only.import(&frame).unwrap();
    assert!(
        status.pending.is_none(),
        "frame imports fully onto base-only state: {status:?}"
    );
    assert_eq!(
        root_text(&base_only, "parents", seed).as_deref(),
        Some("holder-value"),
        "smuggled op wins this fold — its value must BE the holder content",
    );
    assert_eq!(
        deep_root(&base_only, "parents"),
        deep_root(&svc.doc(), "parents"),
        "deep value identical to the live doc in this order too",
    );
    assert_eq!(
        deep_root(&base_only, "order"),
        deep_root(&svc.doc(), "order"),
    );
    assert_eq!(
        root_text(&base_only, "sessions", "01SESSIONTWINAAAAAAAAAAAAA").as_deref(),
        Some(session_body("Twin").as_str()),
        "the lane half lands in this order too",
    );
}

/// Third-write fold comparison (round-13 rework, threads 4828307343 /
/// 4828317028): Loro orders map writes by (lamport, peer) derived from
/// causal depth and peer id — NOT wall-clock milliseconds, so this
/// test controls the logical order structurally instead of sleeping.
/// The smuggled op is authored CONCURRENTLY on the pre-holder base
/// (round-12's fixture forked from a holder-containing snapshot, so
/// its fold was causal-after, not concurrent); staged first, it sits
/// at (lamport 2, peer 1) and loses the tie to the holder's
/// (lamport 2, peer 9) exactly like a lane merge loser. The third
/// write is authored CAUSAL-AFTER the holder state, so its lamport 3
/// strictly outranks the smuggled op — the WITH/WITHOUT histories
/// then fold root for root identical. The only divergence the contract
/// acknowledges is a same-lamport concurrent write ranked below the
/// record — the bound every mandated-persisted lane loser carries.
#[test]
fn smuggled_record_folds_identically_to_record_free_history_under_controlled_order() {
    let seed = "block-seed-000000000000aa";
    let body = session_body("Twin");
    // Shared base (peer 9): the two ops sit at lamport 0 and 1;
    // the holder write continues at lamport 2.
    let base = LoroDoc::new();
    base.set_peer_id(9).unwrap();
    base.get_movable_list("sessions_order").push("x").unwrap();
    base.get_map("parents").insert(seed, "base").unwrap();
    base.commit();
    let pre_bytes = base.export(loro::ExportMode::Snapshot).unwrap();
    // The holder write continues peer 9: (lamport 2, peer 9) — the
    // base's lamport frontier is 1.
    base.get_map("parents")
        .insert(seed, "holder-value")
        .unwrap();
    base.commit();
    let holder_bytes = base.export(loro::ExportMode::Snapshot).unwrap();
    // The smuggler: forks the PRE-holder base, so its fold against
    // the holder is CONCURRENT (round-12's holder-state fork made it
    // causal-after — the frame embedded the holder op). Staging
    // ORDER pins the Lamport ranks — Loro increments Lamport per op,
    // so the parents insert goes FIRST to sit at (lamport 2, peer 1)
    // and lose to the holder's (lamport 2, peer 9) by peer id; the
    // lane entry follows at (lamport 3, peer 1). Counter order
    // matches: parents = counter 0, entry = counter 1.
    let smuggler = LoroDoc::new();
    smuggler.set_peer_id(1).unwrap();
    smuggler.import(&pre_bytes).unwrap();
    smuggler
        .get_map("parents")
        .insert(seed, "holder-value")
        .unwrap();
    smuggler
        .get_map("sessions")
        .insert("01TWINAAAABBBBCCCCDDDDEEEE", body.as_str())
        .unwrap();
    smuggler.commit();
    let smuggle_update = smuggler
        .export(loro::ExportMode::updates(&Default::default()))
        .unwrap();
    // Record-free control: holder state, lane half only (different
    // peer, no off-lane op) — the fold differences isolate the
    // smuggled parents op alone.
    let control = LoroDoc::new();
    control.set_peer_id(2).unwrap();
    control.import(&holder_bytes).unwrap();
    control
        .get_map("sessions")
        .insert("01TWINAAAABBBBCCCCDDDDEEEE", body.as_str())
        .unwrap();
    control.commit();
    let control_update = control
        .export(loro::ExportMode::updates(&Default::default()))
        .unwrap();
    // The third write: authored on the holder state — causal depth
    // puts it at lamport 3, strictly above the smuggled op
    // (lamport 2) with NO wall-clock reliance (the lane entry shares
    // lamport 3 and loses to it by peer id; it folds identically in
    // both arms — same op, same value — so the comparison is
    // unaffected).
    let third = LoroDoc::new();
    third.set_peer_id(3).unwrap();
    third.import(&holder_bytes).unwrap();
    third.get_map("parents").insert(seed, "third").unwrap();
    third.commit();
    let third_update = third
        .export(loro::ExportMode::updates(&Default::default()))
        .unwrap();
    let fold = |extra: &str| {
        let doc = LoroDoc::new();
        doc.import(&holder_bytes).unwrap();
        let status = doc
            .import(if extra == "smuggle" {
                &smuggle_update
            } else {
                &control_update
            })
            .unwrap();
        if extra == "smuggle" {
            // The compared off-lane op must be REAL and IMPORTED in
            // the WITH history (round-13 demand): both peer-1 ops —
            // the lane entry (counter 0) AND the parents insert
            // (counter 1) — land inside the success span, nothing
            // pends.
            assert!(status.pending.is_none(), "smuggle must import: {status:?}");
            // The COMPARED op is CONCURRENT with the holder write,
            // not causal-after it: the fork of the PRE-holder base
            // advances only peer 1's watermark, so the frame carries
            // no peer-9 op at all. (Round-12's holder-state fork
            // shipped the holder op inside the frame — causal-after,
            // a different fold shape than the contract describes.)
            // The frame's dependencies stop at the BASE: importing
            // it onto base-only state leaves nothing pending AND the
            // smuggled op WINS that fold (its value must BE the
            // holder content) — the op is real, self-supported, and
            // its merge against the holder state above is the
            // CONCURRENT shape the contract describes. The fixture's
            // concurrency is by construction (the fork never saw the
            // holder write); the round-12 holder-state fork — which
            // re-shipped the holder op inside the frame, making its
            // fold causal-after — is what this replaced.
            let concurrent = LoroDoc::new();
            concurrent.import(&pre_bytes).unwrap();
            let cst = concurrent.import(&smuggle_update).unwrap();
            assert!(
                cst.pending.is_none(),
                "frame deps must stop at the base: {cst:?}",
            );
            assert_eq!(
                root_text(&concurrent, "parents", seed).as_deref(),
                Some("holder-value"),
                "on base-only state the smuggled op WINS its fold",
            );
            let span = status
                .success
                .get(&smuggler.peer_id())
                .unwrap_or_else(|| panic!("peer-1 ops missing from success: {status:?}"));
            // VersionRange ends are EXCLUSIVE — measured: two smuggler
            // ops report (0,2). Exact equality, not a loose bound: a
            // dropped op would shrink the span.
            assert_eq!(
                (span.0, span.1),
                (0, 2),
                "both smuggler ops (parents insert 0 + lane entry 1) must be imported",
            );
        }
        doc.import(&third_update).unwrap();
        assert_eq!(
            root_text(&doc, "parents", seed).as_deref(),
            Some("third"),
            "the causally-later third write must win the fold ({extra})",
        );
        assert_eq!(
            root_text(&doc, "sessions", "01TWINAAAABBBBCCCCDDDDEEEE").as_deref(),
            Some(body.as_str()),
            "the lane half must land identically ({extra})",
        );
        match doc.get_deep_value() {
            LoroValue::Map(m) => {
                let mut names: Vec<String> = m.unwrap().into_keys().collect();
                names.sort();
                names
            }
            _ => panic!("deep value must be a root map"),
        }
    };
    let with_roots = fold("smuggle");
    let without_roots = fold("control");
    assert_eq!(
        with_roots, without_roots,
        "with and without the smuggled record must leave identical root inventories",
    );
}

/// Round-3 follow-up on the same finding: the SERVER itself creates
/// off-lane roots — `place_block` pushes every block id onto `order`
/// and, for parented blocks, inserts the parent edge into `parents`
/// (app.rs) — so an off-lane root CAN pre-exist, and a net-zero change
/// to it adds nothing to the materialization inventory the test above
/// leans on. The pre-existing-root case must be exercised separately,
/// and this test does exactly that: a mixed frame (legal session entry +
/// net-zero pair on the EXISTING `parents` root) SEVERS — the observer
/// reports `parents` — with nothing persisted and nothing relayed.
///
/// Why the channels together are complete, per op class (the pinned
/// facade suppresses exactly one container event: DELETION — while any
/// net-zero batch necessarily carries at least one insertion/update op
/// whose event is NOT suppressed, which is what fires the touch here):
/// * insert or update op whose value TAKES EFFECT at the import's
///   checkout → the root diff event reports the identity — observed for
///   transient net-zero insertions (this test) and for insertions that
///   WIN a concurrent fold (see `race_folded_offlane_smuggle_severs_
///   whole_frame`) → off-lane sever, whole frame. An insert the fold
///   ERASES takes no effect and emits no event — see the next bullet;
/// * deletion-only batch → the value provably moves → the deep-value
///   delta reports the name (see `removing_a_live_entry...` and the
///   mixed-frame whole-doc byte-stability witness);
/// * materialized-but-valueless root ops → inventory delta (the
///   `viewport` case above);
/// * equal-value re-set → Loro records NO op (true no-op): the export
///   carries only header bytes and the lane's Inert drop is the only
///   possible outcome — there is nothing in the bytes to gate.
/// The single class none of these channels reaches is the FOLD-ERASED
/// insert (round-19 measurement, correcting this block's earlier
/// claim): the op records, its value never takes effect, so no event
/// fires and no value or inventory moves. That class is zero-effect at
/// merge time by definition — the same tolerated posture as lane merge
/// losers (#581, whose persistence the spec mandates) and the
/// equal-value re-sets below, with any later surfacing of the recorded
/// value bounded by the op's own Lamport rank. Pinned as tolerance by
/// `race_fold_erased_offlane_smuggle_verdict_matches_observation`;
/// every class with a merge-time effect stays visible and severs.
#[tokio::test]
async fn net_zero_on_existing_offlane_root_severs() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let mut rx = svc.subscribe_frames();
    // Seed the server's own placement roots exactly as place_block
    // writes them for committed blocks: trunk push + parent edge.
    {
        let doc = svc.doc();
        doc.get_movable_list("order")
            .push("block-seed-000000000000aa")
            .unwrap();
        doc.get_map("parents")
            .insert("block-seed-000000000000aa", "root-seed-000000000000a")
            .unwrap();
    }
    let parents_before = deep_root(&svc.doc(), "parents");
    let order_before = deep_root(&svc.doc(), "order");
    let rep = Rep::new();
    let (frame, want) = rep.stage_tracking(|doc| {
        doc.get_map("sessions")
            .insert("01SESSIONEXISTINGAAAAAAAA", session_body("Exists").as_str())
            .unwrap();
        // Net-zero pair on the PRE-EXISTING off-lane root: the FINAL
        // value does not move (the deep-value channel reports nothing),
        // but the insertion is a recorded op and insert/update ops DO
        // emit diff events — deletions are the one suppressed container
        // event — and that insertion event is what touches `parents`
        // here (PR #21 round 19 comment reconciliation; the doc block
        // above carries the op-class enumeration).
        let pa = doc.get_map("parents");
        pa.insert("smuggled", "value").unwrap();
        pa.delete("smuggled").unwrap();
    });
    // Byte proof the pair really rides the frame, applied to a replica
    // of the SERVER state (review round 9): both staged ops import with
    // nothing pending, the lane half changes, and the pre-existing
    // placement edge stays at the holder value while the smuggled key
    // folds to nothing — the net-zero effect pinned where it matters.
    let probe = LoroDoc::new();
    probe
        .import(
            &svc.doc()
                .export(loro::ExportMode::updates(&Default::default()))
                .unwrap(),
        )
        .unwrap();
    let status = probe.import(&frame).unwrap();
    assert!(
        status.pending.is_none(),
        "both staged ops must import fully: {status:?}"
    );
    // Op COUNT (review round 10): the frontier op (the parents delete)
    // sits inside the imported span, and spans are contiguous from the
    // peer's first imported op — so the insert it folds away imported
    // too. The pair really applied; the absence of the key is a fold
    // result of two imported ops, not a dropped op.
    for id in &want {
        let span = status
            .success
            .get(&id.peer)
            .unwrap_or_else(|| panic!("emitted op {id:?} not in success: {status:?}"));
        assert!(
            span.0 <= id.counter && id.counter < span.1,
            "emitted op {id:?} outside imported span {span:?}",
        );
    }
    assert_eq!(
        root_text(&probe, "parents", "block-seed-000000000000aa").as_deref(),
        Some("root-seed-000000000000a"),
        "the net-zero pair must leave the holder edge exactly as placed",
    );
    assert_eq!(
        root_text(&probe, "sessions", "01SESSIONEXISTINGAAAAAAAA").as_deref(),
        Some(session_body("Exists").as_str()),
        "the lane half must change on the probe",
    );
    let parents_val = match probe.get_deep_value() {
        LoroValue::Map(m) => m
            .unwrap()
            .into_iter()
            .find(|(k, _)| k == "parents")
            .map(|(_, v)| v),
        _ => None,
    };
    let folded = match &parents_val {
        Some(LoroValue::Map(m)) => m.clone().unwrap().into_iter().all(|(k, _)| k != "smuggled"),
        _ => false,
    };
    assert!(
        folded,
        "frame must carry both net-zero ops on parents (root present, key folded): {parents_val:?}",
    );
    let frontiers_before = svc.doc().state_frontiers();
    let v = svc.apply_opinion_frame(&frame).await;
    assert!(matches!(v, OpinionVerdict::Sever(_)), "got {v:?}");
    assert!(reason(&v).contains("parents"), "{}", reason(&v));
    // Whole-frame sever (D2): nothing persisted, nothing relayed, and
    // the placement roots stay byte-equal to the seed — the smuggled
    // key exists nowhere, the lane half landed nowhere. The frontiers
    // assertion catches a partial-apply regression that leaves the map
    // value restored but advanced the doc with extra live ops.
    assert_eq!(deep_root(&svc.doc(), "parents"), parents_before);
    assert_eq!(deep_root(&svc.doc(), "order"), order_before);
    assert_eq!(
        svc.doc().state_frontiers(),
        frontiers_before,
        "a severed frame advanced the live doc"
    );
    assert_eq!(update_rows(&store).await, 0);
    assert!(drain_updates(&mut rx).is_empty(), "nothing relayed");
    assert!(deep_entry(&svc.doc(), "sessions", "01SESSIONEXISTINGAAAAAAAA").is_none());
}

/// Spec: "a fully-applied update confined to the opinion containers shall
/// proceed to schema validation". A concurrent rename that LOSES the map
/// merge is fully applied — its op records, emits no diff, and changes no
/// value, because both clients renamed the same session to the same title
/// from the same base and the winner landed first. The retired zero-diff
/// sever closed the author's connection for ordinary collaboration — and
/// dropping the frame would have pended the author's NEXT frame on ops
/// the server never stored. The loser must land: Applied, persisted,
/// relayed, connection open.
#[tokio::test]
async fn concurrent_rename_loser_applies_persists_and_relays() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let mut rx = svc.subscribe_frames();
    // Seed the entry on the server, then hand both clients the acked base.
    let seed_rep = Rep::new();
    let seed = seed_rep.stage(insert_session(
        "01SESSIONRACEAAAAAAAAAAAA",
        &session_body("start"),
    ));
    assert!(matches!(
        svc.apply_opinion_frame(&seed).await,
        OpinionVerdict::Applied
    ));
    let mut winner = Rep::new();
    winner.ack(&seed);
    let mut loser = Rep::new();
    loser.ack(&seed);
    // The winner's rename reaches the server first.
    let wframe = winner.stage(|doc| {
        doc.get_map("sessions")
            .insert(
                "01SESSIONRACEAAAAAAAAAAAA",
                session_body("renamed").as_str(),
            )
            .unwrap();
    });
    assert!(matches!(
        svc.apply_opinion_frame(&wframe).await,
        OpinionVerdict::Applied
    ));
    // The loser stages from its PRE-winner base and sends the SAME new
    // title: after merge its op is applied yet visibly inert — the value
    // the doc holds already equals what it wrote. The loser's replica
    // has NOT folded the winner's echo: the real race shape.
    let lframe = loser.stage(|doc| {
        doc.get_map("sessions")
            .insert(
                "01SESSIONRACEAAAAAAAAAAAA",
                session_body("renamed").as_str(),
            )
            .unwrap();
    });
    drain_updates(&mut rx);
    // The BASE the next frame will be missing in the counterfactual:
    // the doc as it stands BEFORE the absorbed frame lands (holds the
    // create and the winner's rename, not the loser's op).
    let base_probe = svc.doc().fork();
    let frontiers_before = svc.doc().state_frontiers();
    let v = svc.apply_opinion_frame(&lframe).await;
    assert!(matches!(v, OpinionVerdict::Applied), "got {v:?}");
    // The loser's ops really moved the doc (not inertly dropped — its
    // peer counters are new), the visible title is the merged value,
    // all three frames are in the append-only log, and the loser's bytes
    // relayed to peers.
    assert_ne!(svc.doc().state_frontiers(), frontiers_before);
    assert_eq!(
        deep_entry(&svc.doc(), "sessions", "01SESSIONRACEAAAAAAAAAAAA")
            .and_then(|e| e["title"].as_str().map(str::to_string)),
        Some("renamed".into())
    );
    assert_eq!(update_rows(&store).await, 3);
    assert!(
        !drain_updates(&mut rx).is_empty(),
        "the loser's frame must relay"
    );
    // Causal health — the DEPENDENCE made real (review round 17):
    // the client's apply-on-ack discipline means the author folds the
    // relay echo of `lframe` into its replica BEFORE authoring the
    // next op, so `next` causally DEPENDS on the absorbed frame. The
    // dependence is first PROVEN on a base-only probe: importing
    // `next` into a doc that never saw `lframe` leaves the frame
    // PENDING (missing dependency) — had the gate dropped the
    // merge-loser ops, every author would sit in exactly this state.
    // Then the server's real import must land `next` with nothing
    // pending: the absorbed ops were stored, not dropped.
    loser.ack(&lframe);
    let next = loser.stage(|doc| {
        doc.get_map("sessions")
            .insert(
                "01SESSIONRACEAAAAAAAAAAAA",
                session_body("renamed-again").as_str(),
            )
            .unwrap();
    });
    let probe_status = base_probe
        .import(&next)
        .expect("base-only import of the dependent frame");
    assert!(
        probe_status.pending.is_some(),
        "`next` must causally depend on the absorbed frame: {probe_status:?}"
    );
    // The dependency arriving resolves the pending op on the probe.
    base_probe.import(&lframe).unwrap();
    assert_eq!(
        deep_entry(&base_probe, "sessions", "01SESSIONRACEAAAAAAAAAAAA")
            .and_then(|e| e["title"].as_str().map(str::to_string)),
        Some("renamed-again".into()),
        "the resolved pending must carry the dependent write"
    );
    assert!(
        matches!(
            svc.apply_opinion_frame(&next).await,
            OpinionVerdict::Applied
        ),
        "a frame depending on the absorbed ops must not pend"
    );
}

/// Entries die only by tombstone (D5): a frame that REMOVES a live map
/// key is invisible to every surviving-entry check — it must be refused
/// with code 4, or the removal would persist, free the project path
/// claim with no way to restore it, and leave dangling order ids.
#[tokio::test]
async fn removing_a_live_entry_is_rejected_not_applied() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let mut rx = svc.subscribe_frames();
    let rep = Rep::new();
    // A first frame creates the entry and lands (Applied).
    let create = rep.stage(|doc| {
        doc.get_map("sessions")
            .insert("01SESSIONDELETEDAAAAAAA", session_body("Doomed").as_str())
            .unwrap();
    });
    assert!(
        matches!(
            svc.apply_opinion_frame(&create).await,
            OpinionVerdict::Applied
        ),
        "the create itself must land"
    );
    // Drain the create's own relay so the removal assertion below sees
    // only frames from THIS frame onward.
    drain_updates(&mut rx);
    // The relay echo is in hand: fold it into the replica so the next
    // frame forks from the acked state (the client's apply-on-ack shape).
    let mut rep2 = Rep {
        doc: LoroDoc::new(),
    };
    rep2.ack(&create);
    let del = rep2.stage(|doc| {
        doc.get_map("sessions")
            .delete("01SESSIONDELETEDAAAAAAA")
            .unwrap();
    });
    let v = svc.apply_opinion_frame(&del).await;
    assert!(matches!(v, OpinionVerdict::Rejected(_)), "got {v:?}");
    assert!(
        reason(&v).contains("removed") && reason(&v).contains("deleted:true"),
        "{}",
        reason(&v)
    );
    // Rejected, not applied: the entry survives, only the create's row
    // exists, nothing relayed the removal.
    assert_eq!(
        deep_entry(&svc.doc(), "sessions", "01SESSIONDELETEDAAAAAAA")
            .map(|e| e["title"] == serde_json::json!("Doomed")),
        Some(true)
    );
    assert_eq!(update_rows(&store).await, 1);
    assert!(drain_updates(&mut rx).is_empty());
}

#[tokio::test]
async fn garbage_frames_sever_and_their_bytes_never_persist() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let mut rx = svc.subscribe_frames();

    // Undecodable.
    assert!(matches!(
        svc.apply_opinion_frame(&[0u8, 255, 127, 9, 9, 9]).await,
        OpinionVerdict::Sever(_)
    ));

    // Dependency-less: op2 exported alone, its dep op1 never delivered.
    let rep = Rep::new();
    let op1 = rep.stage(|doc| {
        doc.get_map("sessions")
            .insert("01SESSIONDEP1AAAAAAAAAAAA", session_body("Dep1").as_str())
            .unwrap();
    });
    let dep_doc = LoroDoc::new();
    dep_doc.import(&op1).unwrap(); // the author HAS op1; the server does not
    let floor = dep_doc
        .frontiers_to_vv(&dep_doc.state_frontiers())
        .unwrap_or_default();
    let staging = dep_doc.fork();
    staging
        .get_map("sessions")
        .insert("01SESSIONDEP2AAAAAAAAAAAA", session_body("Dep2").as_str())
        .unwrap();
    let orphan = staging
        .export(loro::ExportMode::updates(&floor))
        .expect("orphan export");
    let v = svc.apply_opinion_frame(&orphan).await;
    assert!(matches!(v, OpinionVerdict::Sever(_)), "got {v:?}");
    assert!(reason(&v).contains("pending"), "{}", reason(&v));

    // Concatenated blobs (probed behavior pinned): pasting two exported
    // updates into one byte string is NOT a valid Loro encoding — the
    // frame fails to DECODE (trailing bytes break the checksum) and the
    // gate severs it as an undecodable blob, so framing games cannot
    // ride the update channel. No pending state here; the genuine
    // causal gap (pending non-empty after a successful import) is the
    // orphan alone above, and the real one-blob half-partial is built
    // below (#7284).
    let mut both = op1.clone();
    both.extend_from_slice(&orphan);
    let before = svc.doc().state_frontiers();
    let v = svc.apply_opinion_frame(&both).await;
    assert!(matches!(v, OpinionVerdict::Sever(_)), "got {v:?}");
    assert_eq!(
        svc.doc().state_frontiers(),
        before,
        "the gapped frame mutated the live doc"
    );

    // Genuine PARTIAL import, one blob (#7284). Loro stamps every op
    // with its author-time causal deps, so ORDER IS EVERYTHING: the
    // independent projects write is authored on an empty doc (deps = ∅,
    // self-contained), and only AFTER it the sessions chain from the
    // other peer arrives — the orphan sessions write authored next
    // carries deps on the foreign peer's ops. Exporting with a floor VV
    // that covers the foreign peer ships the blob WITHOUT those deps:
    // a fresh receiver applies the projects half and leaves the
    // dependency-less sessions write in the pending store — one blob,
    // half-applied for real.
    let floor = dep_doc
        .frontiers_to_vv(&dep_doc.state_frontiers())
        .unwrap_or_default(); // covers the sessions author's ops
    let full = LoroDoc::new();
    full.get_map("projects")
        .insert(
            "01PROJECTSOLOAAAAAAAAAAAA",
            project_json("Solo", &format!("{ALPHA}/solo")).as_str(),
        )
        .unwrap(); // authored FIRST: deps empty, rides self-contained
    full.import(&op1).unwrap(); // foreign ops land BEFORE the orphan
    full.get_map("sessions")
        .insert("01SESSIONDEP2AAAAAAAAAAAA", session_body("Dep2").as_str())
        .unwrap(); // deps cite the ops the floor will hide
    let partial = full
        .export(loro::ExportMode::updates(&floor))
        .expect("partial export");
    // Fixture sanity on a disposable replica: the blob must HALF-apply.
    let probe = LoroDoc::new();
    let detail = probe
        .import_batch_detailed(std::slice::from_ref(&partial))
        .expect("probe import");
    assert!(
        !detail.status.success.is_empty(),
        "fixture must apply the self-contained half"
    );
    assert!(
        detail.status.pending.is_some(),
        "fixture must leave the orphan half pending"
    );
    assert!(
        probe
            .get_map("projects")
            .get("01PROJECTSOLOAAAAAAAAAAAA")
            .is_some(),
        "the applied half must be VISIBLE on the probe"
    );
    assert!(
        probe
            .get_map("sessions")
            .get("01SESSIONDEP2AAAAAAAAAAAA")
            .is_none(),
        "the orphan half must NOT be in the probe doc"
    );
    // The gate must sever on the pending half and commit NEITHER op —
    // the half that would apply on a guardless import included (#475:
    // nothing persists on a severed frame).
    let before = svc.doc().state_frontiers();
    let v = svc.apply_opinion_frame(&partial).await;
    assert!(matches!(v, OpinionVerdict::Sever(_)), "got {v:?}");
    assert!(reason(&v).contains("pending"), "{}", reason(&v));
    assert_eq!(
        svc.doc().state_frontiers(),
        before,
        "the half-applied frame mutated the live doc"
    );
    assert!(deep_entry(&svc.doc(), "projects", "01PROJECTSOLOAAAAAAAAAAAA").is_none());
    assert!(deep_entry(&svc.doc(), "sessions", "01SESSIONDEP1AAAAAAAAAAAA").is_none());
    assert!(deep_entry(&svc.doc(), "sessions", "01SESSIONDEP2AAAAAAAAAAAA").is_none());

    assert_eq!(update_rows(&store).await, 0);
    assert!(drain_updates(&mut rx).is_empty());
    assert!(deep_root(&svc.doc(), "sessions").is_none_or(|v| matches!(
        v,
        LoroValue::Map(m) if m.is_empty()
    )));
}

#[tokio::test]
async fn oversized_frame_severs_before_any_doc_work() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let junk = vec![7u8; FRAME_MAX + 1];
    let v = svc.apply_opinion_frame(&junk).await;
    assert!(matches!(v, OpinionVerdict::Sever(_)), "got {v:?}");
    assert!(reason(&v).contains("exceeds"), "{}", reason(&v));
    assert_eq!(update_rows(&store).await, 0);
}

#[tokio::test]
async fn recovery_required_severs_every_frame_including_benign_duplicates() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let mut rep = Rep::new();
    let frame = rep.stage(insert_session(
        "01SESSIONRECOVAAAAAAAAAAAA",
        &session_body("R"),
    ));
    assert!(matches!(
        svc.apply_opinion_frame(&frame).await,
        OpinionVerdict::Applied
    ));
    rep.ack(&frame);
    svc.set_recovery_required();
    // A fresh write during recovery: sever.
    let later = rep.stage(insert_session(
        "01SESSIONRECOV2AAAAAAAAAA",
        &session_body("R2"),
    ));
    assert!(matches!(
        svc.apply_opinion_frame(&later).await,
        OpinionVerdict::Sever(_)
    ));
    // The same-bytes benign resend, inert in any other state, also severs:
    // recovery precedes every other lane outcome.
    assert!(matches!(
        svc.apply_opinion_frame(&frame).await,
        OpinionVerdict::Sever(_)
    ));
    assert_eq!(
        update_rows(&store).await,
        1,
        "only the pre-flag write persisted"
    );
}

// ---------------------------------------------------------------- inert

#[tokio::test]
async fn benign_full_resend_is_inert() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let mut rx = svc.subscribe_frames();
    let mut rep = Rep::new();
    let frame = rep.stage(insert_session(
        "01SESSIONDUPAAAAAAAAAAAAA",
        &session_body("Dup"),
    ));
    assert!(matches!(
        svc.apply_opinion_frame(&frame).await,
        OpinionVerdict::Applied
    ));
    assert_eq!(drain_updates(&mut rx).len(), 1, "one relay for the apply");
    rep.ack(&frame);
    // Exact resend: everything already known — no row, no relay, no close.
    assert!(matches!(
        svc.apply_opinion_frame(&frame).await,
        OpinionVerdict::Inert
    ));
    assert_eq!(update_rows(&store).await, 1);
    assert!(
        drain_updates(&mut rx).is_empty(),
        "the inert frame relayed nothing"
    );
}

#[tokio::test]
async fn order_lists_tolerate_missing_duplicate_and_dead_ids() {
    // D3: "ids pointing at missing or tombstoned entries are tolerated
    // (renderers filter)" — and a duplicate id is the client's DESIGNED
    // re-fork replay artifact (D4), never schema poison. A frame whose
    // order list carries a dangling id, a tombstoned id, and the same id
    // twice must APPLY.
    let dir = TempDir::new().unwrap();
    let (svc, _store) = service(&dir).await;
    let mut rep = Rep::new();
    let dead = "01PROJECTDEADAAAAAAAAAAAA";
    let f = rep.stage(insert_project(dead, "Dead", &format!("{ALPHA}/dead")));
    assert!(matches!(
        svc.apply_opinion_frame(&f).await,
        OpinionVerdict::Applied
    ));
    rep.ack(&f);
    let tomb = rep.stage(|doc| {
        doc.get_map("projects")
            .insert(
                dead,
                format!(r#"{{"name":"Dead","path":"{ALPHA}/dead","deleted":true}}"#).as_str(),
            )
            .unwrap();
    });
    assert!(matches!(
        svc.apply_opinion_frame(&tomb).await,
        OpinionVerdict::Applied
    ));
    rep.ack(&tomb);
    let messy = rep.stage(|doc| {
        let list = doc.get_movable_list("projects_order");
        list.push("01NEVEREXISTEDAAAAAAAAAAAAA").unwrap(); // missing
        list.push(dead).unwrap(); // tombstoned
        list.push(dead).unwrap(); // duplicate (replay artifact)
    });
    let v = svc.apply_opinion_frame(&messy).await;
    assert!(
        matches!(v, OpinionVerdict::Applied),
        "D3 tolerates missing/dead/duplicate order ids, got {v:?}: {}",
        reason(&v)
    );
}

// ------------------------------------------------------------ apply path

#[tokio::test]
async fn clean_update_applies_persists_blockless_and_relays_to_everyone() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    // Two peers plus the author's SECOND connection — the relay must
    // reach all of them, the author included (the echo is the ack, D4).
    let mut a2 = svc.subscribe_frames();
    let mut p1 = svc.subscribe_frames();
    let mut p2 = svc.subscribe_frames();

    let rep = Rep::new();
    let frame = rep.stage(|doc| {
        doc.get_map("projects")
            .insert(
                "01PROJECTCLEANAAAAAAAAAAA",
                project_json("Clean", &format!("{ALPHA}/work")).as_str(),
            )
            .unwrap();
        doc.get_movable_list("projects_order")
            .push("01PROJECTCLEANAAAAAAAAAAA")
            .unwrap();
    });
    assert!(matches!(
        svc.apply_opinion_frame(&frame).await,
        OpinionVerdict::Applied
    ));
    assert_eq!(update_rows(&store).await, 1, "exactly one update row");
    assert_eq!(block_rows(&store).await, 0, "no block row for an opinion");
    for rx in [&mut a2, &mut p1, &mut p2] {
        let got = drain_updates(rx);
        assert_eq!(got.len(), 1, "every connection got the frame");
        assert_eq!(got[0], frame[..], "the relay is the frame's own bytes");
    }
    // Applied to the LIVE doc with the exact entity text.
    assert_eq!(
        deep_entry(&svc.doc(), "projects", "01PROJECTCLEANAAAAAAAAAAA").unwrap()["path"],
        format!("{ALPHA}/work")
    );
}

#[tokio::test]
async fn unknown_fields_and_absurd_values_relay_verbatim() {
    let dir = TempDir::new().unwrap();
    let (svc, _store) = service(&dir).await;
    let mut rx = svc.subscribe_frames();
    let rep = Rep::new();
    let body = r#"{"title":"🎉 <script>alert(1)</script> \"quoted\"","project":"01NOSUCHPROJECTAAAAAAAAAAAA","tip":null,"future":{"nested":[1,2,3]},"deleted":true,"weird":-0.0}"#;
    let frame = rep.stage(insert_session("01SESSIONWEIRDAAAAAAAAAAA", body));
    let v = svc.apply_opinion_frame(&frame).await;
    assert!(matches!(v, OpinionVerdict::Applied), "got {v:?}");
    let got = drain_updates(&mut rx);
    assert_eq!(got[0], frame[..], "relay is byte-exact, never rewritten");
    let landed = deep_entry(&svc.doc(), "sessions", "01SESSIONWEIRDAAAAAAAAAAA").unwrap();
    assert_eq!(landed["future"]["nested"][2], 3, "unknown fields survive");
    assert_eq!(
        landed["project"], "01NOSUCHPROJECTAAAAAAAAAAAA",
        "dangling project refs pass — the server stays blind to refs"
    );
}

// ------------------------------------------------------- err-4 (shape)

#[tokio::test]
async fn shape_failures_reject_without_apply_and_lane_stays_live() {
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let mut rx = svc.subscribe_frames();
    let rep = Rep::new();
    let cases: Vec<(&str, &str, &str)> = vec![
        ("01SESSIONBADAAAAAAAAAAAAA", r#"{"project":"x"}"#, "title"),
        (
            "01SESSIONNOTDELAAAAAAAAAA",
            r#"{"project":"01PARENT000000000000000000","title":"ND","tip":null,"deleted":false}"#,
            "deleted",
        ),
        ("01SESSIONNOJSONAAAAAAAAAA", "not json at all", "JSON"),
        (
            "01SESSIONNOTIPAAAAAAAAAAA",
            r#"{"project":"01PARENT000000000000000000","title":"Ghost","tip":"01NOTACOMMITTEDBLOCKAAAAAAAA"}"#,
            "not a committed block",
        ),
        (
            "01SESSIONNOKEYTIPAAAAAAAA",
            r#"{"project":"01PARENT000000000000000000","title":"NoKey"}"#,
            "`tip`",
        ),
    ];
    for (id, body, needle) in cases {
        let frame = rep.stage(insert_session(id, body));
        let v = svc.apply_opinion_frame(&frame).await;
        assert!(matches!(v, OpinionVerdict::Rejected(_)), "{id}: got {v:?}");
        assert!(reason(&v).contains(needle), "{id}: {}", reason(&v));
    }

    // Oversized entry (past the 64 KiB bound).
    let huge = session_body(&"x".repeat(ENTRY_MAX));
    let big = rep.stage(insert_session("01SESSIONHUGEAAAAAAAAAAAA", &huge));
    let v = svc.apply_opinion_frame(&big).await;
    assert!(matches!(v, OpinionVerdict::Rejected(_)), "got {v:?}");
    assert!(reason(&v).contains("bytes"), "{}", reason(&v));

    // Nothing landed, nothing persisted, the lane is still live: a valid
    // write after five shape failures applies.
    assert_eq!(update_rows(&store).await, 0);
    assert!(drain_updates(&mut rx).is_empty());
    let good = rep.stage(insert_session(
        "01SESSIONAFTERAAAAAAAAAAA",
        &session_body("After"),
    ));
    assert!(matches!(
        svc.apply_opinion_frame(&good).await,
        OpinionVerdict::Applied
    ));
}

#[tokio::test]
async fn changing_an_existing_tip_to_a_missing_block_rejects_unapplied() {
    // The shape matrix above CREATES a session with a missing tip; this
    // CHANGES an existing session's tip — the changed-tip store lookup
    // must reject without applying: the live entry keeps its old body,
    // nothing beyond the seed persists, nothing beyond the seed relays.
    let dir = TempDir::new().unwrap();
    let (svc, store) = service(&dir).await;
    let mut rx = svc.subscribe_frames();
    let rep = Rep::new();
    let seed = rep.stage(insert_session(
        "01SESSIONMVAAAAAAAAAAAA",
        &session_body("Mv"),
    ));
    assert!(
        matches!(
            svc.apply_opinion_frame(&seed).await,
            OpinionVerdict::Applied
        ),
        "seed must land"
    );
    assert!(!drain_updates(&mut rx).is_empty(), "seed relays");
    let mut rep2 = Rep::new();
    rep2.ack(&seed); // the author's view: the session exists, tip null
    let bad = rep2.stage(insert_session(
        "01SESSIONMVAAAAAAAAAAAA",
        r#"{"project":"01PARENT000000000000000000","title":"Mv","tip":"01NOTACOMMITTEDBLOCKAAAAAAAA"}"#,
    ));
    let v = svc.apply_opinion_frame(&bad).await;
    assert!(matches!(v, OpinionVerdict::Rejected(_)), "got {v:?}");
    assert!(
        reason(&v).contains("not a committed block"),
        "{}",
        reason(&v)
    );
    // Not applied: the live entry still carries the seed body verbatim.
    let Some(loro::ValueOrContainer::Value(LoroValue::String(live))) =
        svc.doc().get_map("sessions").get("01SESSIONMVAAAAAAAAAAAA")
    else {
        panic!("seed entry present as string");
    };
    assert_eq!(live.as_str(), session_body("Mv"));
    // Exactly the seed's row persisted; nothing relayed after its echo.
    assert_eq!(update_rows(&store).await, 1);
    assert!(drain_updates(&mut rx).is_empty());
}

// ------------------------------------------------------- path discipline

#[tokio::test]
async fn path_grammar_matrix() {
    let dir = TempDir::new().unwrap();
    let (svc, _store) = service(&dir).await;
    let mut rep = Rep::new();

    // Each rejection stages a FRESH id against the un-advanced replica:
    // rejected bytes never enter the synced doc, so no dep chains form.
    let rejects: Vec<(&str, String, &str)> = vec![
        ("01PROJECTOUTSIDEAAAAA", "/etc/passwd".into(), "not below"),
        (
            "01PROJECTLOOKALIKEAAAA",
            format!("{ALPHA}X/sub"),
            "not below",
        ),
        (
            "01PROJECTRELATIVEAAA",
            "projects/alpha/x".into(),
            "absolute",
        ),
        (
            "01PROJECTDOTDOTAAAAAA",
            format!("{ALPHA}/../beta"),
            "forbidden",
        ),
        (
            "01PROJECTDOTDOTOUTAAA",
            "/projects/../beta".into(),
            "forbidden",
        ),
        (
            // A trailing slash is NORMALIZED (D3 `/a/b` = `/a/b/`), not
            // a grammar error — so this must fail on ROOTS, proving
            // normalization did not smuggle it under ALPHA.
            "01PROJECTTRAILINGAAAA",
            format!("{ALPHA}X/sub/"),
            "not below",
        ),
        (
            "01PROJECTDOUBLESLASHA",
            "/projects//alpha".into(),
            "empty component",
        ),
    ];
    for (id, path, needle) in &rejects {
        let frame = rep.stage(insert_project(id, "P", path));
        let v = svc.apply_opinion_frame(&frame).await;
        assert!(
            matches!(v, OpinionVerdict::Rejected(_)),
            "{path}: got {v:?}"
        );
        assert!(reason(&v).contains(needle), "{path}: {}", reason(&v));
    }

    // Exact match of a declared root is accepted…
    let at_root = rep.stage(insert_project("01PROJECTATROOTAAAAAA", "Root", ALPHA));
    assert!(matches!(
        svc.apply_opinion_frame(&at_root).await,
        OpinionVerdict::Applied
    ));
    rep.ack(&at_root);
    // …and a path below a declared root needs nothing on disk (existence
    // is never checked — the whole lane touches no filesystem).
    let deep_nonexistent = rep.stage(insert_project(
        "01PROJECTDEEPNODISKAAAA",
        "Deep",
        &format!("{ALPHA}/definitely/not/on/disk"),
    ));
    let v = svc.apply_opinion_frame(&deep_nonexistent).await;
    assert!(
        matches!(v, OpinionVerdict::Applied),
        "declared-root paths need no disk existence, got {v:?}: {}",
        reason(&v)
    );
}

#[tokio::test]
async fn path_uniqueness_matrix() {
    let dir = TempDir::new().unwrap();
    let (svc, _store) = service(&dir).await;
    let mut rep = Rep::new();

    // Create p1 at /alpha/x.
    let p1 = "01PROJECTUNI1AAAAAAAAAA";
    let f = rep.stage(insert_project(p1, "One", &format!("{ALPHA}/x")));
    assert!(matches!(
        svc.apply_opinion_frame(&f).await,
        OpinionVerdict::Applied
    ));
    rep.ack(&f);

    // Create p2 at the same live path: rejected (create).
    let p2 = "01PROJECTUNI2AAAAAAAAAA";
    let f = rep.stage(insert_project(p2, "Two", &format!("{ALPHA}/x")));
    let before = svc.doc().state_frontiers();
    let v = svc.apply_opinion_frame(&f).await;
    assert!(matches!(v, OpinionVerdict::Rejected(_)), "got {v:?}");
    assert!(reason(&v).contains("unique"), "{}", reason(&v));
    assert_eq!(
        svc.doc().state_frontiers(),
        before,
        "a rejected frame mutated the live doc"
    );
    assert!(deep_entry(&svc.doc(), "projects", p2).is_none());

    // p2 lives at its own path…
    let own = rep.stage(insert_project(p2, "Two", &format!("{ALPHA}/y")));
    assert!(matches!(
        svc.apply_opinion_frame(&own).await,
        OpinionVerdict::Applied
    ));
    rep.ack(&own);
    // …re-pointing it onto p1's live path: same refusal (re-point).
    let f = rep.stage(insert_project(p2, "Two", &format!("{ALPHA}/x")));
    let before = svc.doc().state_frontiers();
    let v = svc.apply_opinion_frame(&f).await;
    assert!(matches!(v, OpinionVerdict::Rejected(_)), "got {v:?}");
    assert!(reason(&v).contains("unique"), "{}", reason(&v));
    assert_eq!(
        svc.doc().state_frontiers(),
        before,
        "a rejected re-point mutated the live doc"
    );
    assert!(
        deep_entry(&svc.doc(), "projects", p2)
            .is_some_and(|e| e.get("path").and_then(|p| p.as_str()) == Some(&format!("{ALPHA}/y"))),
        "the rejected re-point must leave p2 on its own path"
    );

    // Two same-path creates INSIDE ONE frame: the projected-state check
    // sees both and refuses the frame whole — BOTH twins, not one.
    let before = svc.doc().state_frontiers();
    let both = rep.stage(|doc| {
        doc.get_map("projects")
            .insert(
                "01PROJECTTWINLAAAAAAAAA",
                project_json("L", &format!("{ALPHA}/twin")).as_str(),
            )
            .unwrap();
        doc.get_map("projects")
            .insert(
                "01PROJECTTWINRAAAAAAAAA",
                project_json("R", &format!("{ALPHA}/twin")).as_str(),
            )
            .unwrap();
    });
    let v = svc.apply_opinion_frame(&both).await;
    assert!(matches!(v, OpinionVerdict::Rejected(_)), "got {v:?}");
    assert!(reason(&v).contains("unique"), "{}", reason(&v));
    assert_eq!(
        svc.doc().state_frontiers(),
        before,
        "the twin-create rejection mutated the live doc"
    );
    assert!(deep_entry(&svc.doc(), "projects", "01PROJECTTWINLAAAAAAAAA").is_none());
    assert!(deep_entry(&svc.doc(), "projects", "01PROJECTTWINRAAAAAAAAA").is_none());

    // Delete frees the folder: tombstone p1, then claim its path.
    let f = rep.stage(|doc| {
        doc.get_map("projects")
            .insert(
                p1,
                format!(r#"{{"name":"One","path":"{ALPHA}/x","deleted":true}}"#).as_str(),
            )
            .unwrap();
    });
    assert!(matches!(
        svc.apply_opinion_frame(&f).await,
        OpinionVerdict::Applied
    ));
    rep.ack(&f);
    let claim = rep.stage(insert_project(
        "01PROJECTCLAIMAAAAAAA",
        "Claim",
        &format!("{ALPHA}/x"),
    ));
    let v = svc.apply_opinion_frame(&claim).await;
    assert!(
        matches!(v, OpinionVerdict::Applied),
        "a tombstoned project does not hold its path, got {v:?}: {}",
        reason(&v)
    );
    rep.ack(&claim);

    // Undelete p1 into the since-claimed folder: rejected (undelete).
    let undelete = rep.stage(insert_project(p1, "One", &format!("{ALPHA}/x")));
    let before = svc.doc().state_frontiers();
    let v = svc.apply_opinion_frame(&undelete).await;
    assert!(matches!(v, OpinionVerdict::Rejected(_)), "got {v:?}");
    assert!(reason(&v).contains("unique"), "{}", reason(&v));
    assert_eq!(
        svc.doc().state_frontiers(),
        before,
        "the undelete rejection mutated the live doc"
    );
    assert!(
        deep_entry(&svc.doc(), "projects", p1)
            .is_some_and(|e| e.get("deleted").and_then(|d| d.as_bool()) == Some(true)),
        "the rejected undelete must leave p1 tombstoned"
    );

    // D3 normalization: the `/a/b` == `/a/b/` EQUALITY holds — the
    // trailing-slash spelling of p2's live `/alpha/y` passes grammar and
    // loses the uniqueness contest against p2 (the spelling the spec
    // legalizes is accepted, and no near-name twin can form beside it).
    let slash = rep.stage(insert_project(
        "01PROJECTSLASHEQAAAAA",
        "Eq",
        &format!("{ALPHA}/y/"),
    ));
    let v = svc.apply_opinion_frame(&slash).await;
    assert!(
        matches!(v, OpinionVerdict::Rejected(_)),
        "got {v:?}: {}",
        reason(&v)
    );
    assert!(
        reason(&v).contains("unique"),
        "must lose on normalized-path uniqueness, not grammar: {}",
        reason(&v)
    );
}

// ------------------------------------------------------------ restart

#[tokio::test]
async fn restart_replay_carries_entities_to_a_fresh_service() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let mut svc = DocService::open(store.clone()).await.unwrap();
    svc.with_project_roots(vec![ALPHA.into(), BETA.into()]);
    let rep = Rep::new();
    let f = rep.stage(|doc| {
        doc.get_map("sessions")
            .insert(
                "01SESSIONRESTARTAAAAAAA",
                // Byte-exact `encodeEntry` output for a SessionEntry — the
                // canonical field order the web codec emits (JSON key
                // insertion order): the same bytes a browser sends.
                r#"{"project":"01PARENT000000000000000000","title":"Persisted","tip":null}"#,
            )
            .unwrap();
        doc.get_movable_list("sessions_order")
            .push("01SESSIONRESTARTAAAAAAA")
            .unwrap();
    });
    assert!(matches!(
        svc.apply_opinion_frame(&f).await,
        OpinionVerdict::Applied
    ));
    drop(svc);

    // Fresh boot from the same store: the boot replay must restore entity
    // state — block-less rows included.
    let svc2 = DocService::open(store).await.unwrap();
    assert_eq!(
        deep_entry(&svc2.doc(), "sessions", "01SESSIONRESTARTAAAAAAA").unwrap()["title"],
        "Persisted"
    );
}

// ------------------------------------------------- ws-level rate bound

mod ws {
    use super::*;
    use futures_util::{FutureExt, TryStreamExt};
    use server::app::AppState;
    use server::provider::ScriptedProvider;
    use server::sync::{TAG_ERR, TAG_HELLO, TAG_UPDATE, hello_payload};
    use std::net::SocketAddr;
    use std::time::Duration;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

    async fn serve(dir: &TempDir) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        serve_clocked(dir, None).await
    }

    /// `serve` with the reader's opinion-rate clock replaced (PR #21
    /// round 19): the controlled rate test installs a FIXED clock so
    /// the burst boundary is structural — refill accrues exactly zero
    /// no matter how long the gate latency stretches the flood.
    async fn serve_clocked(
        dir: &TempDir,
        clock: Option<Arc<dyn (Fn() -> std::time::Instant) + Send + Sync>>,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let store = open_store(dir).await;
        let mut service = DocService::open(store.clone()).await.unwrap();
        service.with_project_roots(vec![ALPHA.into(), BETA.into()]);
        if let Some(clock) = clock {
            service.with_opinion_clock(clock);
        }
        let state = Arc::new(AppState::new(
            Arc::new(service),
            store,
            Arc::new(ScriptedProvider::new("x").chunk_size(8)),
        ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = state.router();
        let handle = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        (addr, handle)
    }

    async fn join(
        addr: SocketAddr,
    ) -> (
        WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
        LoroDoc,
    ) {
        let (mut ws, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
        let doc = LoroDoc::new();
        let vv = doc
            .frontiers_to_vv(&doc.state_frontiers())
            .unwrap_or_default()
            .encode();
        let mut hello = vec![TAG_HELLO];
        hello.append(&mut hello_payload(loro::LORO_VERSION, &vv));
        ws.send(Message::Binary(hello.into())).await.unwrap();
        (ws, doc)
    }

    /// Read the hello answer and the join's initial catch-up update and
    /// import it (PR #21 round 20, thread 4843202440): once this returns
    /// the server has registered the peer — its subscription exists and
    /// its catch-up was exported — so any frame the peer later sees is
    /// proof of delivery ACROSS work already in flight, not of a join
    /// that raced in after the fact. Bounded: a missing catch-up fails.
    async fn catch_up_first(
        ws: &mut WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
        doc: &LoroDoc,
    ) {
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(10), ws.next())
                .await
                .expect("join catch-up frame timed out")
                .expect("join socket alive")
                .expect("join frame readable");
            let Message::Binary(b) = frame else { continue };
            match b.first() {
                Some(&TAG_UPDATE) => {
                    doc.import(&b[1..]).unwrap();
                    return;
                }
                Some(&TAG_ERR) => panic!("server rejected the join: {b:?}"),
                _ => {}
            }
        }
    }

    /// Per-connection token bucket: breach SEVERS the abuser with a
    /// code-2 rate err and leaves other live connections untouched.
    /// The burst-capacity boundary (all 20 pass, frame 21 severs with
    /// no refill) is pinned deterministically by `OpinionRate`'s unit
    /// tests on a synthetic clock. An echo-count assertion here would
    /// race the writer's biased sever arm: with the gate tail detached,
    /// the err branch can close the socket before queued gate echoes
    /// flush, so the echo total is not a load-stable witness. What only
    /// the wire proves lives here: enough back-to-back frames that no
    /// plausible refill accrual pays for them, an eventual code-2
    /// rate-sever with close, and B unaffected.
    ///
    /// A READS WHILE FLOODING (`try_next` before every send): an unread
    /// socket lets the server's echo queue fill the write buffer until
    /// the biased jam arm force-closes — possibly before the err frame
    /// is written — which under suite load dropped the err (observed
    /// 2/13). The interleaved drain keeps buffers flowing so
    /// err-before-close holds on every load; echo COUNTS stay
    /// unasserted (still load-dependent).
    #[tokio::test(flavor = "multi_thread")]
    async fn opinion_rate_breach_severs_and_spares_other_peers() {
        let dir = TempDir::new().unwrap();
        let (addr, server) = serve(&dir).await;
        let (mut a, a_doc) = join(addr).await;
        // B joins BEFORE the flood: a peer connected only after A closed
        // proves nothing about connections alive during the breach — if
        // the rate-limit path ever severed every peer, this ordering is
        // what catches it.
        let (mut b, b_doc) = join(addr).await;
        // B's join catch-up frame arrives before the flood: the server
        // sends it after registering B's live subscription, so importing
        // it guarantees that registration completed — B's socket is
        // provably a live-subscriber during A's breach, not a joiner
        // that could still be mid-handshake when the flood severs A.
        let mut synced = false;
        for _ in 0..32 {
            let Ok(Some(Ok(Message::Binary(f)))) =
                tokio::time::timeout(Duration::from_secs(10), b.next()).await
            else {
                break;
            };
            if f.first() == Some(&TAG_UPDATE) {
                b_doc.import(&f[1..]).unwrap();
                synced = true;
                break;
            }
        }
        assert!(synced, "B never received its join catch-up frame");

        // Pump-loop observation state: the first err frame's code, and
        // whether the stream ended (see doc comment). The reason text
        // is checked where captured — no cross-loop carrier needed.
        let mut err_code: i32 = -1;
        let mut saw_close = false;
        // Starvation detector: if a 3 s read/write timeout fires on OUR
        // side, either this process or the SERVER task was descheduled
        // long enough to make every delivery promise unsatisfiable — the
        // server's reader then never processes the flood (no breach, no
        // err, no close) or its writer stalls into the jam arm (close
        // before the queued err). Both are environment, not regression.
        // Only a never-stalled run may demand delivery; the err SHAPE
        // (code 2 + rate reason, recorded at capture) is asserted
        // unconditionally — a received frame's bytes cannot depend on
        // the scheduler.
        let mut self_stalled = false;
        let rep = Rep { doc: a_doc };
        // Author and SHOOT frames back-to-back — no round-trip pacing.
        // 80 total: enough that no plausible CI refill accrual (≤ a few
        // seconds of drain ⇒ a few dozen bonus tokens) can pay for all
        // of them, so the breach is guaranteed; and the first 20 land
        // with no round-trip gap for the refill to widen. Echo POSITION
        // relative to the err is NOT asserted: the writer's sever arm is
        // biased above queued live frames and the gate's commit tail is
        // a detached owner, so wire order is not a contract — only the
        // by-close totals are.
        let mut ids: Vec<String> = Vec::new();
        'flood: while ids.len() < 80 {
            // Read-first pump: never leave the socket unread across the
            // burst (drains echoes so the server's writer cannot jam
            // while we still owe frames).
            match a.try_next().now_or_never() {
                Some(Ok(Some(Message::Binary(f)))) => {
                    if f.first() == Some(&TAG_ERR) && err_code == -1 {
                        err_code = f.get(1).copied().unwrap_or(0) as i32;
                        let reason = String::from_utf8_lossy(&f[2..]).to_string();
                        assert_eq!(err_code, 2, "rate sever carried code {err_code}");
                        assert!(reason.contains("rate"), "unexpected sever reason: {reason}");
                    }
                }
                Some(Ok(Some(_))) => {}
                Some(Ok(None)) | Some(Err(_)) => {
                    saw_close = true;
                    break 'flood;
                }
                // Queue empty: our turn to speak. A 3 s timeout here
                // means the server's reader is not draining our writes
                // — starvation either way (our CPU or the server task).
                None => {
                    let i = ids.len() as u32;
                    let id = format!("01SESSIONRATE{i:013}");
                    let frame = rep.stage({
                        let id = id.clone();
                        move |doc| {
                            doc.get_map("sessions")
                                .insert(id.as_str(), session_body("Rate").as_str())
                                .unwrap();
                        }
                    });
                    let mut f = vec![TAG_UPDATE];
                    f.extend_from_slice(&frame);
                    match tokio::time::timeout(
                        Duration::from_secs(3),
                        a.send(Message::Binary(f.into())),
                    )
                    .await
                    {
                        Err(_elapsed) => {
                            self_stalled = true;
                            break 'flood;
                        }
                        Ok(Err(_)) => break 'flood,
                        Ok(Ok(())) => ids.push(id),
                    }
                }
            }
        }
        // Finish the stream: drain to the close. A 3 s read timeout on a
        // not-yet-closed stream marks starvation — the server task was
        // descheduled past any delivery promise it could keep.
        if !saw_close {
            for _ in 0..256 {
                match tokio::time::timeout(Duration::from_secs(3), a.next()).await {
                    Ok(Some(Ok(Message::Binary(f)))) => {
                        if f.first() == Some(&TAG_ERR) && err_code == -1 {
                            err_code = f.get(1).copied().unwrap_or(0) as i32;
                            let reason = String::from_utf8_lossy(&f[2..]).to_string();
                            assert_eq!(err_code, 2, "rate sever carried code {err_code}");
                            assert!(reason.contains("rate"), "unexpected sever reason: {reason}");
                        }
                    }
                    Ok(Some(Ok(_))) => {}
                    Ok(Some(Err(_))) | Ok(None) => {
                        saw_close = true;
                        break;
                    }
                    Err(_) => {
                        self_stalled = true;
                        break;
                    }
                }
            }
        }
        // Load-independent assertions only (the property a socket test
        // may carry under CI parallelism — the rate unit matrix holds the
        // deterministic verdict and delivery proof on an injectable
        // clock): the err FRAME SHAPE is demanded at capture above,
        // wherever it lands. Delivery itself (err received; stream
        // closed) is demanded only in a never-stalled run: with a 3 s
        // timeout on every pump step, a stall on EITHER side (our CPU,
        // the server task) makes the server's reader never reach the
        // breach (no err, no close — a healthy server with a frozen
        // observer) or its writer stall into the jam arm (close before
        // the queued err — a legitimate D6 posture toward a peer that
        // stopped reading). Neither is a regression.
        if self_stalled {
            eprintln!(
                "rate socket test: 3s pump timeout (self or server starved); \
                 sever delivery not demanded"
            );
        } else {
            assert!(saw_close, "the abuser's connection was never severed");
            assert_ne!(
                err_code, -1,
                "a never-stalled run must receive the code-2 rate err"
            );
        }

        // B's ORIGINAL socket — open across the whole flood — still
        // commits and gets its echo: one connection's bucket is global
        // to that connection only.
        let rep = Rep { doc: b_doc };
        let (frame, want) = rep.stage_tracking(|doc| {
            doc.get_map("sessions")
                .insert("01SESSIONSPAREDAAAAAAAA", session_body("Spared").as_str())
                .unwrap();
        });
        let mut f = vec![TAG_UPDATE];
        f.extend_from_slice(&frame);
        b.send(Message::Binary(f.into())).await.unwrap();
        // The ack is frontier coverage (B's join catch-up carries the
        // 20 accepted flood entries — presence of the key proves nothing).
        // Deadline, not a frame count: A's accepted flood echoes can
        // queue ahead of B's own echo, and a fixed 32-read budget would
        // quit on a legitimately BACKLOGED-but-healthy socket (the
        // import on the 33rd read then goes unjudged). Coverage is
        // re-checked after every import; the wait is bounded by the
        // deadline, not by an allowed backlog.
        let mut acked = false;
        let ack_deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let have = rep.doc.state_frontiers();
            if want.iter().all(|w| have.iter().any(|h| &h == w)) {
                acked = true;
                break;
            }
            let budget = ack_deadline.saturating_duration_since(tokio::time::Instant::now());
            if budget.is_zero() {
                break;
            }
            let Ok(Some(Ok(Message::Binary(bb)))) = tokio::time::timeout(budget, b.next()).await
            else {
                break;
            };
            if bb.first() == Some(&TAG_UPDATE) {
                rep.doc.import(&bb[1..]).unwrap();
            }
        }
        assert!(acked, "the clean peer's write never acked");
        // PR #21 round 19 (Minor): honesty about what this run proved.
        // B's ack counts as an ISOLATION pass only against positive
        // evidence that A breached; a starved run that skipped both A
        // legs proves only that a second peer keeps committing while
        // the server may not have reached the flood at all. The
        // unconditional isolation-with-proven-breach demand lives in
        // the controlled sibling, which carries its own clean-peer leg
        // behind a breach it never skips.
        if err_code == -1 && !saw_close {
            eprintln!(
                "rate socket test: no A breach observed (starved run); \
                 B's ack is a liveness check only — isolation unproven \
                 this run (controlled sibling carries the demanded leg)"
            );
        }
        server.abort();
    }

    /// Controlled rate-breach path (round-8, demanded by the reviewer of
    /// the flood test's starvation escape; round 19: clock-driven): a
    /// separate socket case that pins the err-before-close contract for
    /// a peer whose socket never stalled, while the flood test above
    /// keeps the closure + peer-isolation legs.
    ///
    /// Admission timing is STRUCTURAL, not latency-dependent (PR #21
    /// round 19): the reader's rate clock is a fixed manual Instant, so
    /// the bucket refills nothing across the flood — frames 1..20 drain
    /// the burst capacity, frame 21 breaches regardless of how slowly
    /// the gate services each frame. (Before the seam, a flood stretched
    /// past ~24 ms/frame let the 10/s refill pay the overage and no
    /// breach ever fired — this test only passed while the machine was
    /// quick.) The 3 s/10 s timeouts remain as pure starvation detectors
    /// and still FAIL rather than skip; the code-2, rate-reason, and
    /// closure asserts below stay unconditional.
    ///
    /// Why the demand can be UNCONDITIONAL here (for a run that observes
    /// no 3 s pump timeout): the writer's jam arm — the only legitimate
    /// close-without-err path — fires only when a write to us stalls
    /// past WRITE_CAP, which requires our receive WINDOW to close; the
    /// server's total output here (≤ 26 small echoes + err + close, a
    /// few KB) is orders of magnitude under any window the loopback
    /// negotiates, so the window never closes and the jam arm can never
    /// fire. Every server write therefore completes and lands in our
    /// kernel buffer, where TCP order puts the err bytes before the
    /// close — regardless of how the scheduler treats US. The only
    /// remaining failure mode is the SERVER task being frozen (never
    /// reaching the breach at all), and that manifests as a 3 s read or
    /// send timeout on our side — which FAILS here (round 8: an open
    /// silent socket is the regression itself, never a skip). A breach
    /// is structurally guaranteed by the fixed clock pinned above:
    /// 26 zero-refill frames against a 20-token burst cannot all be
    /// admitted.
    ///
    /// Isolation leg (PR #21 round 20, thread 4843202440): B performs
    /// its full join — hello answered, initial catch-up imported —
    /// BEFORE frame 1 of the flood, stages its write on a fork that
    /// predates every flood op, and sends at frame 10 of 26 while ten
    /// admitted frames are mid-gate. The pump imports B's frames and
    /// yields every iteration (cooperative runtime), and B's ack is
    /// demanded BEFORE A's close is observed — the ack crosses an
    /// actively-abused server, not a post-mortem one.
    #[tokio::test]
    async fn rate_breach_delivers_code_two_err_before_close_controlled() {
        let dir = TempDir::new().unwrap();
        // Fixed reader clock (round 19): one Instant, forever. Refill is
        // delta-driven, so a frozen delta accrues exactly zero tokens —
        // the burst boundary depends on nothing but the frame count.
        let epoch = std::time::Instant::now();
        let clock: Arc<dyn (Fn() -> std::time::Instant) + Send + Sync> = Arc::new(move || epoch);
        let (addr, server) = serve_clocked(&dir, Some(clock)).await;
        let (mut a, a_doc) = join(addr).await;
        // PR #21 round 19 (Minor): the clean peer joins BEFORE the
        // flood and stays open across it. This run observes the breach
        // UNCONDITIONALLY (a starved server task panics here rather
        // than skipping), so its acknowledgment after the sever is an
        // isolation pass with positive breach evidence — the demand
        // the flood sibling can only make conditionally.
        let (mut b, b_doc) = join(addr).await;
        // Registration is PROVEN before the flood (round 20): hello
        // answered and the join's initial catch-up imported for BOTH
        // peers, so B cannot have joined after A's breach.
        catch_up_first(&mut a, &a_doc).await;
        catch_up_first(&mut b, &b_doc).await;
        let rep = Rep { doc: a_doc };
        let mut rep_b = Rep { doc: b_doc };
        // B's write stages pre-flood (its fork predates every flood op)
        // and goes out at frame 10 of 26 — mid-flood, with ten admitted
        // frames already queued through the gate.
        let (b_frame, b_want) = rep_b.stage_tracking(|doc| {
            doc.get_map("sessions")
                .insert("01SESSIONCTRLSPAREDAAAAAA", session_body("CtrlSpared"))
                .unwrap();
        });
        let mut acked_mid_flood = false;
        let mut b_pushes = 0u32;
        let mut err: Option<(u8, String)> = None;
        let mut saw_close = false;
        // Starvation detector (same 3 s pump discipline as the flood
        // test): a read timeout means the server reader never reached
        // our frames; a send timeout means the server reader stopped
        // draining us. Timeouts FAIL here (round-8): the controlled
        // test is the deterministic delivery demand — an open silent
        // socket is the regression itself, never a skip.
        let mut sent = 0u32;
        while sent < 26 && !saw_close && err.is_none() {
            // Read-first pump: drain whatever is ready so our window
            // stays open and the server's writer never queues on us.
            match a.try_next().now_or_never() {
                Some(Ok(Some(Message::Binary(f)))) => {
                    if f.first() == Some(&TAG_ERR) && err.is_none() {
                        let code = f.get(1).copied().unwrap_or(0);
                        let reason = String::from_utf8_lossy(&f[2..]).to_string();
                        assert_eq!(code, 2, "rate sever carried code {code}");
                        assert!(reason.contains("rate"), "unexpected sever reason: {reason}");
                        err = Some((code, reason));
                    }
                }
                Some(Ok(Some(_))) => {}
                Some(Ok(None)) | Some(Err(_)) => saw_close = true,
                None => {
                    let id = format!("01SESSIONCTRL{sent:013}");
                    let frame = rep.stage({
                        let id = id.clone();
                        move |doc| {
                            doc.get_map("sessions")
                                .insert(id.as_str(), session_body("Ctrl").as_str())
                                .unwrap();
                        }
                    });
                    let mut f = vec![TAG_UPDATE];
                    f.extend_from_slice(&frame);
                    match tokio::time::timeout(
                        Duration::from_secs(3),
                        a.send(Message::Binary(f.into())),
                    )
                    .await
                    {
                        Err(_elapsed) => {
                            panic!(
                                "controlled rate test: 3s SEND timeout after \
                                 {sent} frames — the server reader stalled \
                                 mid-burst; if the CI machine is starved \
                                 this raises, never silently skips"
                            );
                        }
                        // A send FAIL means the server already severed:
                        // the pump's tail loop below still demands the
                        // err it must have written before closing.
                        Ok(Err(_)) => break,
                        Ok(Ok(())) => sent += 1,
                    }
                }
            }
            // Frame 10 of 26, then RE-PUSH until the ack lands, capped
            // at 8 attempts. The single shot at frame 10 raced A's close
            // on starved CI runners (three flakes, same assert: a 2-core
            // machine can drain A's whole burst before B's gate is
            // serviced once — scheduling, not policy). A re-sent known
            // update is inert at the lane (an all-known frame imports
            // zero ops and drops, #475 posture), so re-pushing IS a
            // client retry. The cap keeps B inside its own frozen-clock
            // 20-token burst (join already spent a few). The DEMAND is
            // unchanged: the ack must still land MID-FLOOD, before A's
            // close is read (thread 4843202440).
            if sent >= 10 && !acked_mid_flood && b_pushes < 8 {
                b_pushes += 1;
                let mut bf = vec![TAG_UPDATE];
                bf.extend_from_slice(&b_frame);
                b.send(Message::Binary(bf.into())).await.unwrap();
            }
            match b.try_next().now_or_never() {
                Some(Ok(Some(Message::Binary(bb)))) => match bb.first() {
                    Some(&TAG_UPDATE) => {
                        rep_b.doc.import(&bb[1..]).unwrap();
                    }
                    other => panic!(
                        "the clean peer received a non-update frame \
                         (tag {other:?}) while A's flood was in flight: \
                         isolation broken"
                    ),
                },
                Some(Ok(Some(_))) => {}
                Some(Ok(None)) | Some(Err(_)) => panic!(
                    "the clean peer's socket closed while A's flood was \
                     still in flight: isolation broken"
                ),
                None => {}
            }
            if !acked_mid_flood {
                let have = rep_b.doc.state_frontiers();
                acked_mid_flood = b_want.iter().all(|w| have.iter().any(|h| &h == w));
            }
            // Cooperative scheduler: on a current-thread runtime the
            // server's B tasks run only when WE yield; without this the
            // pump could spin all 26 frames without B's gate being
            // serviced once.
            tokio::task::yield_now().await;
        }
        // Finish the stream (await-drain: buffered frames may still be
        // owed when the breach fires). A read timeout FAILS the test:
        // an open socket with no err after every frame was written is
        // exactly the rate-accounting regression, and skipping on
        // timeout would pass it (round-8). 10 s bounds the legal
        // scheduler stall at this frame size (jam-close impossible,
        // see doc comment).
        let mut dbg_tail = 0u32;
        while !saw_close {
            dbg_tail += 1;
            if dbg_tail % 25 == 1 {
                eprintln!("DBG tail iter={dbg_tail}");
            }
            match tokio::time::timeout(Duration::from_secs(10), a.next()).await {
                Ok(Some(Ok(Message::Binary(f)))) => {
                    if f.first() == Some(&TAG_ERR) && err.is_none() {
                        let code = f.get(1).copied().unwrap_or(0);
                        let reason = String::from_utf8_lossy(&f[2..]).to_string();
                        assert_eq!(code, 2, "rate sever carried code {code}");
                        assert!(reason.contains("rate"), "unexpected sever reason: {reason}");
                        err = Some((code, reason));
                    }
                }
                Ok(Some(Ok(_))) => {}
                Ok(Some(Err(_))) | Ok(None) => saw_close = true,
                Err(_elapsed) => panic!(
                    "controlled rate test: 10s read timeout after every \
                     frame was written and the socket stayed OPEN with no \
                     code-2 err — rate accounting regressed (this branch \
                     must fail, not skip: round-8)"
                ),
            }
        }
        let (code, reason) = err.expect(
            "every frame was written; the code-2 rate err must arrive \n             before the close — the writer flushes the err before \n             queueing Close (tungstenite prioritises control \n             frames; close-without-err is a regression)",
        );
        assert_eq!(code, 2);
        assert!(reason.contains("rate"));
        assert!(saw_close, "err sent but connection never closed");

        // Isolation verdict with positive breach evidence (thread
        // 4843202440): B registered and caught up before frame 1, its
        // write rode mid-flood at frame 10, and its ack was imported by
        // the pump WHILE A's flood was still in flight — demanded here,
        // before A's close is observed, not after it. A sever or err
        // reaching B mid-flood already failed in the pump arm above.
        assert!(
            acked_mid_flood,
            "clean peer's write never acked WHILE A's flood was in \
             flight (mid-flood ack demanded, PR #21 round 20 thread \
             4843202440) — isolation across the flood unproven"
        );

        // Round-22 (thread 4851110286): survival needs POSITIVE
        // evidence on B's socket after A's close — the pump stopped
        // reading B the moment A's 26th send ended, so a queued echo
        // arriving after that point could strand the mid-flood
        // verdict on stale evidence. Send a FRESH write on B's
        // original socket and read B under ONE bounded deadline until
        // that write acks: queued echoes may arrive and import freely
        // (they are accepted, not skipped), while a B severed by A's
        // breach fails the read with None or an err frame, and a
        // silent socket breaches the deadline.
        let (b2_frame, b2_want) = rep_b.stage_tracking(|doc| {
            doc.get_map("sessions")
                .insert("01SESSIONCTRLSPAREDAAAAAB", session_body("CtrlSpared2"))
                .unwrap();
        });
        let mut f = vec![TAG_UPDATE];
        f.extend_from_slice(&b2_frame);
        b.send(Message::Binary(f.into()))
            .await
            .expect("B send after A's close: a severed clean peer must not get here silently");
        let mut b_closed = false;
        let acked_after_close = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match b.try_next().await {
                    Ok(None) | Err(_) => {
                        b_closed = true;
                        return false;
                    }
                    Ok(Some(Message::Binary(bytes))) => {
                        let bytes = bytes.to_vec();
                        if bytes.first() == Some(&TAG_ERR) {
                            return false; // an err to B = not spared
                        }
                        // ack() imports the frame payload (the wire
                        // tag byte is framing, not update bytes); the
                        // write is acked when the staging frontiers
                        // it minted are covered by the replica's VV.
                        rep_b.ack(&bytes[1..]);
                        let vv = rep_b
                            .doc
                            .frontiers_to_vv(&rep_b.doc.state_frontiers())
                            .unwrap_or_default();
                        if b2_want
                            .iter()
                            .all(|id| vv.get(&id.peer).is_some_and(|c| *c > id.counter))
                        {
                            return true;
                        }
                    }
                    Ok(Some(_)) => {}
                }
            }
        })
        .await
        .unwrap_or(false);
        assert!(
            acked_after_close,
            "clean peer's post-close write never acked within 10s \
             (socket closed: {b_closed}) — a surviving healthy peer \
             acks a fresh write; B's mid-flood ack alone is not \
             survival evidence (PR #21 round 22, thread 4851110286)"
        );
        server.abort();
    }
}

/// Poll a pinned future exactly once with a noop waker; `Some(output)`
/// when Ready (PR #21 round 20, thread 4843202463). One poll is one
/// deterministic scheduler step owned by THIS task — a Pending verdict
/// cannot be manufactured by a spawned task that never got polled.
fn poll_pin<F>(fut: &mut std::pin::Pin<&mut F>) -> Option<F::Output>
where
    F: std::future::Future,
{
    use std::task::{Context, Poll, Waker};
    match fut.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(v) => Some(v),
        Poll::Pending => None,
    }
}

/// PR #21 round-10 (thread 746): catch-up completeness. A frame admitted
/// over the wire must be IN the next join's snapshot — never committed
/// after the export so it reaches the new subscriber only as a live
/// update while the client judged its watermark from the snapshot. Hold
/// the admission count exactly as the WS reader does at frame arrival,
/// run the gate commit in a task, and start a join: it must not export
/// until the admission drains, and its catch-up must carry the effect.
#[tokio::test]
async fn join_catch_up_drains_admitted_opinions_before_exporting() {
    let dir = TempDir::new().unwrap();
    let (svc, _store) = service(&dir).await;
    let svc = Arc::new(svc);
    // Exactly what run_peer does on wire arrival, before the gate task.
    let inflight = svc.opinion_arrived();
    // PR #21 rounds 19-20 (thread 4843202463): poll the join future
    // DIRECTLY, once, with a noop waker, while the admission guard is
    // held and NO commit exists yet — nothing else can hold the
    // `commits` mutex in this window, so a drain-less `join_snapshot`
    // would take it and EXPORT inside this very poll and run to Ready
    // (failing the assertion below). The drain implementation parks
    // the join on the completion notification instead, so the poll is
    // Pending for the admission's whole uncommitted life — and because
    // the poll happens on THIS task, Pending here is proof about the
    // future, not about whether a spawned task ever got scheduled
    // (round 20: awaiting a JoinHandle proved only the wait timed out).
    let empty_vv = loro::VersionVector::default();
    let join = svc.join_snapshot(&empty_vv);
    tokio::pin!(join);
    assert!(
        poll_pin(&mut join).is_none(),
        "join reached the doc while an admitted opinion was still \
         uncommitted — the drain never ran"
    );
    // Only now does the committed frame run — under the still-held
    // admission guard the parked join cannot pass its drain; after the
    // release it must finish, and its catch-up must carry the effect.
    let rep = Rep::new();
    let frame = rep.stage(insert_session(
        "01SESSIONDRAINEDAAAAAAAA",
        &session_body("Drained"),
    ));
    assert!(
        svc.commit_opinion(&frame).await.unwrap(),
        "the staged session entry must apply"
    );
    drop(inflight); // the admission guard releases
    let result = loop {
        if let Some(done) = poll_pin(&mut join) {
            break done;
        }
        // Let the runtime deliver the completion notification the noop
        // waker dropped; the loop is bounded by the drain contract
        // itself (the admission already completed).
        tokio::task::yield_now().await;
    };
    let (_live, _eph, catch_up) = result.expect("join after drain");
    let replica = LoroDoc::new();
    replica.import(&catch_up).unwrap();
    assert_eq!(
        root_text(&replica, "sessions", "01SESSIONDRAINEDAAAAAAAA").as_deref(),
        Some(session_body("Drained").as_str()),
        "the drained frame must ride the catch-up",
    );
}
