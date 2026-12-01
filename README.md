# volhv

LLM harness with server-held project state and rich visualisation.
Live capability specs: `openspec/specs/` (currently: settings, logging). The
block-graph domain model was settled after Loro fit-verification; the build
sequence and binding invariants live in `PLAN.md`, the storage design in the
`server-block-store` change.

## Development

Requires Nix with flakes enabled. Enter the dev shell:

```sh
nix develop          # or: direnv allow (needs nix-direnv host-side)
```

Pinned toolchain: Rust 1.99.x, Node 24 + pnpm, sqlx-cli, just.
Planning work: `openspec list` (active changes) and `openspec validate --specs`.
