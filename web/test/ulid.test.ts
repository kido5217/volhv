// ULID module (sessions task 4.2): Crockford base32 shape, same-ms
// monotonicity, rapid-mint uniqueness, clock-skew tolerance.

import { describe, expect, test } from "vitest";
import { ulid } from "../src/ulid";

const CROCKFORD = /^[0-9A-HJKMNP-TV-Z]{26}$/; // no I, L, O, U

describe("ULID shape", () => {
  test("26 chars of Crockford base32", () => {
    for (let i = 0; i < 50; i++) expect(ulid()).toMatch(CROCKFORD);
  });
});

describe("ULID ordering and uniqueness", () => {
  test("two mints inside one millisecond differ and sort ascending", () => {
    const now = 1_700_000_000_000;
    const a = ulid(now);
    const b = ulid(now);
    expect(a).not.toBe(b);
    expect(a < b).toBe(true); // lexicographic = time order (D1)
  });

  test("N rapid mints are all unique", () => {
    const ids = new Set<string>();
    for (let i = 0; i < 2000; i++) ids.add(ulid());
    expect(ids.size).toBe(2000);
  });

  test("N rapid mints come out already sorted", () => {
    const ids: string[] = [];
    for (let i = 0; i < 2000; i++) ids.push(ulid());
    const sorted = [...ids].sort();
    expect(ids).toEqual(sorted);
  });

  test("a clock step backwards cannot untime the next id", () => {
    const now = 1_800_000_000_000;
    const a = ulid(now);
    const b = ulid(now - 5_000); // NTP dragged the wall clock back
    expect(a < b).toBe(true);
  });

  test("a later millisecond always sorts after every earlier one", () => {
    const early = ulid(1_900_000_000_000);
    const late = ulid(1_900_000_000_001);
    expect(early < late).toBe(true);
  });

  // Last in this file: mint state is module-level, and this test
  // deliberately jumps the stamp far past any wall clock used elsewhere.
  test("80-bit same-ms overflow advances the stamp instead of repeating an id", () => {
    // Deterministic reach into the ~0-probability wrap branch: seed the
    // CSPRNG once so the first random suffix is ALL-ONES; the next
    // same-ms mint increments 0xFF×10, wraps to zero, and must advance
    // the millisecond stamp rather than re-issue the id.
    const real = globalThis.crypto.getRandomValues.bind(globalThis.crypto);
    const T0 = 2 ** 45; // above every clock this suite can produce
    try {
      globalThis.crypto.getRandomValues = ((buf: Uint8Array) => {
        buf.fill(0xff);
        return buf;
      }) as typeof globalThis.crypto.getRandomValues;
      const seeded = ulid(T0);
      // Crockford index 31 is 'Z' — 80 ones encode as sixteen Zs.
      expect(seeded.slice(10)).toBe("Z".repeat(16));
      globalThis.crypto.getRandomValues = ((buf: Uint8Array) => {
        buf.fill(0);
        return buf;
      }) as typeof globalThis.crypto.getRandomValues;
      const wrapped = ulid(T0); // same ms: increment(all-ones) wraps
      expect(wrapped.slice(10)).toBe("0".repeat(16)); // re-rolled (stubbed zeros)
      expect(wrapped.slice(0, 10)).toBe("1000000001"); // stamp advanced by 1 ms
      expect(seeded < wrapped).toBe(true); // monotonic across the wrap
      // And no repeat: the wrap path cannot re-issue the previous id.
      expect(wrapped).not.toBe(seeded);
    } finally {
      globalThis.crypto.getRandomValues = real;
    }
  });
});
