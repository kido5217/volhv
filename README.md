# volhv

LLM harness with server-held project state and rich visualisation.
Live capability specs: `openspec/specs/` (currently: settings). The block-graph
domain model is under re-examination after Loro fit-verification findings; its
first draft was removed (see git history at 40e43eb).

## Development

Requires Nix with flakes enabled. Enter the dev shell:

```sh
nix develop          # or: direnv allow (needs nix-direnv host-side)
```

Pinned toolchain: Rust 1.99.x, Node 24 + pnpm, sqlx-cli, just.
Planning work: `openspec list` (active changes) and `openspec validate --specs`.
