# volhv

LLM harness with server-held project state and rich visualisation.
Domain model: `openspec/changes/block-graph-model/`.

## Development

Requires Nix with flakes enabled. Enter the dev shell:

```sh
nix develop          # or: direnv allow (needs nix-direnv host-side)
```

Pinned toolchain: Rust 1.99.x, Node 24 + pnpm, sqlx-cli, just.
Planning work: `openspec status --change block-graph-model`.
