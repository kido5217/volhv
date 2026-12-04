# volhv

LLM harness with server-held project state and rich visualisation.
Live capability specs: `openspec/specs/` — that directory is the list. The
block-graph domain model was settled after Loro fit-verification; the build
sequence and binding invariants live in `PLAN.md`, the storage design in the
`server-block-store` change.

## Development

Requires Nix with flakes enabled. Enter the dev shell (it carries the full
toolchain — Rust, Node + **pnpm**, sqlx-cli, just, versions pinned by
`flake.lock` — pnpm is a hard dev-shell requirement for `web/`, no npm/yarn):

```sh
nix develop          # or: direnv allow (needs nix-direnv host-side)
```

## Running the skeleton

```sh
# One-time: copy volhv.example.toml to volhv.toml and set a real [llm]
# key — submissions 503 without one.
cargo run -p server -- serve    # API + WS on 127.0.0.1:8765, API only

# …or serve the page from the same origin. Subshell keeps this shell at
# the repo root, where --dist web/dist resolves correctly:
(cd web && pnpm install && pnpm build)    # client -> web/dist
cargo run -p server -- serve --dist web/dist
```

Client development runs Vite's dev server with proxies: `pnpm dev` in
`web/` serves the page on :5173 and forwards `/ws`, `/turn`, and
`/blocks` to the server on :8765, so both origins behave identically.
Production is just `volhv serve` — the server ships its own client and
its own CRDT WASM (never a CDN; the handshake rejects version-skewed
peers — see `LORO_PAIR_VERSION`).

Planning work: `openspec list` (active changes) and `openspec validate
--specs` — the CLI is not in the dev shell; install it with
`npm install -g @fission-ai/openspec@2.2.0`.

> **CI note:** `.github/workflows/ci.yml` runs the full gate (cargo
> build/clippy/test, loro lockstep guard, web tests/build, CDN scan,
> openspec validate). `web/dist/` is **not** committed — CI's web-build
> step builds it. Locally, run `pnpm build` in `web/` before `volhv
> serve`, or point `--dist` at wherever the build output lands.
