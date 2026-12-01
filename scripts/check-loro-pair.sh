#!/usr/bin/env bash
# Lockstep guard (walking-skeleton task 8.1, design D5): the Rust `loro`
# and npm `loro-crdt` versions MUST be the identical release — their
# binary update format has no cross-version compatibility and there is no
# compatibility policy upstream. Fails CI on any mismatch, including a
# version that drifted from the recorded pair.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo_ver=$(awk '/^name = "loro"$/ {found=1} found && /^version = / {gsub(/[" ]/,"",$3); print $3; exit}' Cargo.lock)
pnpm_ver=$(node -e '
  const { readFileSync } = require("node:fs");
  const lock = readFileSync("web/pnpm-lock.yaml", "utf8");
  // The importers block for the single workspace package: pnpm records
  // specifier + resolved version; take the resolved one.
  const m = lock.match(/^\s+loro-crdt:\n\s+specifier: .*\n\s+version: (.+)$/m);
  if (!m) { console.error("loro-crdt not found in web/pnpm-lock.yaml importers"); process.exit(1); }
  console.log(m[1].replace(/^:/, "").split("@").pop());
')
pair_ver=$(cat LORO_PAIR_VERSION)

fail() { echo "loro lockstep guard FAILED: $*" >&2; exit 1; }

[ -n "$cargo_ver" ] || fail "loro not found in Cargo.lock"
[ -n "$pnpm_ver" ] || fail "loro-crdt resolved version unparsable"
[ "$cargo_ver" = "$pnpm_ver" ] || fail "Cargo.lock loro=$cargo_ver != pnpm loro-crdt=$pnpm_ver"
[ "$cargo_ver" = "$pair_ver" ] || fail "pair drifted from LORO_PAIR_VERSION=$pair_ver (cargo=$cargo_ver); renegotiate design D5 and update all three"

echo "loro lockstep OK: $cargo_ver"
