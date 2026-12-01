# Design

## Context

Follows the merged `server-settings` change (archived as 2026-12-01-server-settings). `normalized_http_url` (server/src/settings/mod.rs) parses with the `url` crate and stores the normalized string; the `url` crate follows WHATWG: it trims surrounding C0/space, strips tab/LF/CR anywhere, and accepts userinfo. Review findings F2/F3 (round 3) are the consequences.

## Decisions

### D1 — Gate before parsing, check userinfo after
Pre-parse: reject any string containing `char::is_whitespace() || char::is_control()` (legitimate URLs carry percent-encoded equivalents, so nothing valid is lost). Post-parse: reject non-empty `username()` or present `password()`. Everything else keeps WHATWG normalization as-is (`https:/x` → `https://x/` stays accepted — scheme+host criteria met).
Alternatives rejected: redacting userinfo in `render` (leaves credentials in `Debug` of stored settings and in any future consumer); post-parse whitespace check (the parser already deleted the evidence before we could see it).

### D2 — Key-name warning lives in the example file
Unknown-key errors must name the key (shipped spec requirement); an operator who puts a secret in a key name therefore echoes it themselves. One header bullet in `volhv.example.toml` is the whole mitigation — the spec text stays as-is because the naming behavior is deliberate.

## Risks / Trade-offs

- [Whitespace rejection is a behavior change for configs that relied on silent trimming] — trimming only ever produced a mismatched checked/stored pair; a loud startup error naming `llm.url` is strictly clearer for a single-operator box.

## Migration Plan

None — no state, no stored configs with trimmed URLs on this operator's box (dev.db holds no config; `volhv.toml` is hand-written). Rollback = revert the commit.

## Open Questions

- Whether to also reject non-ASCII hosts (IDNA normalization is a similar silent rewrite) — deferred; no evidence of need, and the `url` crate's IDNA handling is standards-conformant. Same family, named by review: invisible format characters (Unicode Cf, e.g. zero-width space — neither whitespace nor control, so the raw-char gate passes them) that the parser strips from hosts, and percent-encoded host bytes the parser percent-decodes before IDNA; both are pre-existing WHATWG behavior, credential-free, and identical at this change's base — a future security pass may choose host-comparison normalization or a non-portable-host reject.
