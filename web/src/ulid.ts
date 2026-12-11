//! Hand-rolled ULID (sessions design D1): entity ids are client-minted,
//! never content hashes (#299). 26 chars of Crockford base32 = 48-bit
//! millisecond timestamp + 80-bit random, so ids sort lexicographically
//! by mint time and collide only if the random suffix does. No npm dep
//! is allowed here (design D7), and crypto.getRandomValues is the
//! platform CSPRNG on both node (tests) and the browser.

const ENCODING = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"; // Crockford: no I, L, O, U

let lastMs = -1;
let lastRandom: Uint8Array<ArrayBufferLike> = new Uint8Array(10); // 80 bits, big-endian

/**
 * Mint a fresh ULID. Monotonic within one millisecond: while the clock
 * reads the same ms as the previous mint (or runs backwards — clock skew
 * never untimes an id), the random part increments instead of
 * re-rolling, so consecutive mints differ AND sort ascending.
 * `now` is injectable for tests; production calls use the wall clock.
 */
export function ulid(now: number = Date.now()): string {
  let ms = Math.floor(now);
  if (ms < lastMs) ms = lastMs; // clock skew: keep ids time-sorting
  let random: Uint8Array;
  if (ms === lastMs) {
    random = Uint8Array.from(lastRandom);
    increment(random);
    if (random.every((b) => b === 0)) {
      // 80-bit wrap inside one ms (~0 probability): advance the stamp
      // rather than repeat an id.
      ms = lastMs + 1;
      random = randomBytes();
    }
  } else {
    random = randomBytes();
  }
  lastMs = ms;
  lastRandom = random;
  return encodeTime(ms) + encodeRandom(random);
}

function randomBytes(): Uint8Array<ArrayBufferLike> {
  const bytes = new Uint8Array(10);
  globalThis.crypto.getRandomValues(bytes);
  return bytes;
}

function increment(bytes: Uint8Array<ArrayBufferLike>): void {
  for (let i = bytes.length - 1; i >= 0; i--) {
    bytes[i] = (bytes[i]! + 1) & 0xff;
    if (bytes[i] !== 0) return; // no carry past this byte
  }
}

/** 48-bit ms → 10 chars, most significant first (lexicographic = numeric). */
function encodeTime(ms: number): string {
  let out = "";
  // ms is well under 2^48 for any real clock; BigInt keeps the 5-bit
  // shifts exact without juggling 32-bit halves.
  let v = BigInt(Math.min(ms, 2 ** 48 - 1));
  for (let i = 0; i < 10; i++) {
    out = ENCODING[Number(v & 0x1fn)]! + out;
    v >>= 5n;
  }
  return out;
}

/** 80 random bits → 16 chars over the same 5-bit big-endian stream. */
function encodeRandom(bytes: Uint8Array): string {
  let out = "";
  let acc = 0;
  let bits = 0;
  for (const byte of bytes) {
    acc = (acc << 8) | byte;
    bits += 8;
    while (bits >= 5) {
      bits -= 5;
      out += ENCODING[(acc >>> bits) & 0x1f]!;
    }
  }
  // 80 bits is an exact multiple of 5 — no leftover group.
  return out;
}
