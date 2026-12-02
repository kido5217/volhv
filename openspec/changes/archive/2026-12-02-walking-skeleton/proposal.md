# Proposal

## Why

The block store is proven in isolation, but nothing in volhv talks to a browser yet. The riskiest integration paths — Loro sync over WebSockets, WASM version pinning, stream-end commit ordering, pending-update durability — are cheapest to force while they are still cheap to redo. This change draws one thin line through every component so that changes 3 (llm-turn) and 4 (web-canvas) can proceed independently on a fixed wire contract.

## What Changes

- The `volhv` binary gains a `serve` command hosting an Axum app on the configured bind address: built web assets, a block-content read API (`GET /blocks`, `GET /blocks/:id`), a prompt endpoint (`POST /turn`), and one WS sync endpoint.
- The server hosts a single global Loro document (branch ordering as `LoroMovableList`, map entries; never LoroTree). Peers join over WS: version-stamped handshake (reject mismatched peers), version-vector catch-up, then live update broadcast. Loro updates are persisted as BLOB rows in the same SQL transaction as the block row they belong to — restart loses nothing.
- A `Provider` trait with a scripted implementation: submitting a prompt streams fake tokens over an ephemeral channel (`loro::awareness::EphemeralStore`, cumulative value per in-flight turn), and at stream end commits one `response` block row + its Loro update atomically. Mid-stream joiners (page reload during generation) see the partial text.
- A `web/` pnpm workspace (Vite, vanilla-TS) whose build output — including the lockfile-pinned `loro-crdt` WASM — is served by the server itself (never a CDN). A stub page (plain list, no canvas) shows blocks appearing live in every connected browser.
- No auth beyond the version stamp; single global doc; room names and multi-project scoping deferred (mirrors the bare block store).

## Capabilities

### New Capabilities

- `realtime-sync`: server-hosted Loro document replicas — boot of the sync surface from resolved settings, WS endpoint, version-stamped handshake with mismatch rejection, version-vector catch-up on join, live update broadcast, and transactional persistence of every applied update so restart loses no committed state.
- `turn-streaming`: generation turns from prompt submission to committed block — scripted provider streaming, ephemeral (non-persisted) token fan-out with cumulative per-turn values so mid-stream joiners recover partial text, and a single atomic commit of block + Loro update at stream end.
- `web-client`: the browser replica the server itself serves — built assets including the pinned CRDT runtime, the same-origin block-content read surface it consumes, client version stamp matching the server's, and a live-updating view of committed blocks.

### Modified Capabilities

- `settings`: adds the `[server]` section — a `listen` bind-address key resolved through the same single `resolve()` ladder with fail-fast validation.

## Impact

- `server/` crate: new axum + WS dependency, new `loro` dependency, `Provider` trait + scripted impl, HTTP/WS modules alongside the existing store; migrations gain a Loro-update table (append-only, like blocks).
- Repo root gains a `web/` pnpm workspace; `server` serves its build output (dev flow uses a Vite proxy).
- `volhv.toml` / `volhv.example.toml` gain a `[server]` section.
- No changes to block-store semantics, logging, or existing settings keys.
