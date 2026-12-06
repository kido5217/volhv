// CROSS-LANGUAGE DECODE GUARD (walking-skeleton task 7.2, the mandated
// FIRST test): the pinned `loro-crdt` build must apply the byte fixtures
// captured by the Rust `loro` side. If anything here fails, the pair is
// broken and design D2 must be renegotiated before any client module code
// is trusted.

import { readFileSync } from "node:fs";
import { EphemeralStore, LoroDoc } from "loro-crdt";
import { describe, expect, test } from "vitest";

const FIXTURES = new URL("../../server/tests/fixtures/loro/", import.meta.url);
const fixture = (name: string): Uint8Array => {
  try {
    return new Uint8Array(readFileSync(new URL(name, FIXTURES)));
  } catch (e) {
    // The Rust spike captures these bytes (untracked; CI runs it before this
    // guard). On a bare checkout they don't exist yet — say what to run.
    throw new Error(
      `fixture ${name} unreadable — run \`cargo test -p server --test loro_spike\` from the repo root to capture it, then re-run this test (${(e as Error).message})`,
      { cause: e },
    );
  }
};

// Values written by server/tests/loro_spike.rs when it captured these bytes.
const META_TITLE = "walking skeleton";
const ORDER_EXPECTED = ["01JBLOCKPROMPT0000000000G", "01JBLOCKRESPONSE0000000000"];
const TURN_KEY = "turn:01JBPROMPT00000000000000";

// apply() re-checks each entry's timestamp against the RECEIVER's timeout
// (stale entries are silently dropped), and fixtures can be applied long
// after capture (a stale local run on dev machines) — so the guard store
// carries ~100 years. The guard verifies BYTE DECODING, not TTL expiry
// (loro_spike covers expiry); the fixtures must decode whenever the guard
// runs. A day's TTL here was a silent 24 h time bomb. Live peers use 60 s;
// semantics under test are TTL-independent. (loro-crdt logs a benign
// setTimeout-overflow warning for the internal sweep timer; expiry itself is
// timestamp-gated — verified on 1.19.1: entries survive past the clamped
// 1 ms timer.)
const FIXTURE_TTL = 3_153_600_000_000;

describe("Rust -> wasm doc updates decode with the pinned loro-crdt", () => {
  test("doc_update fixture imports into a fresh doc with the exact shape", () => {
    const doc = new LoroDoc();
    doc.import(fixture("doc_update_000.bin"));
    const deep = doc.getMovableList<string>("order").toArray();
    expect(deep).toEqual(ORDER_EXPECTED);
    expect(doc.getMap("meta").get("title")).toBe(META_TITLE);
    expect(doc.frontiers().length).toBeGreaterThan(0);
  });
});

describe("Rust -> wasm ephemeral updates decode with the pinned loro-crdt", () => {
  test("delta fixtures apply in arrival order with LWW values", () => {
    const store = new EphemeralStore(FIXTURE_TTL);
    for (const name of ["ephemeral_delta_000.bin", "ephemeral_delta_001.bin", "ephemeral_delta_002.bin"]) {
      store.apply(fixture(name));
    }
    expect(store.get(TURN_KEY)).toBe("hello");
    expect(store.get("cursor:peer-2")).toBe("7");
    store.destroy();
  });

  test("reverse arrival order still converges (timestamp LWW)", () => {
    const store = new EphemeralStore(FIXTURE_TTL);
    for (const name of ["ephemeral_delta_002.bin", "ephemeral_delta_001.bin", "ephemeral_delta_000.bin"]) {
      store.apply(fixture(name));
    }
    expect(store.get(TURN_KEY)).toBe("hello");
    store.destroy();
  });

  test("encode_all snapshot restores every live entry (mid-stream join path)", () => {
    const store = new EphemeralStore(FIXTURE_TTL);
    store.apply(fixture("ephemeral_all000.bin"));
    expect(store.get(TURN_KEY)).toBe("hello");
    expect(store.get("cursor:peer-2")).toBe("7");
    store.destroy();
  });
});
