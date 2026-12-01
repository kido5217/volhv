# Proposal: settings-url-hardening

## Why

Review round 3 on server-settings (post-merge, 2026-12-01) found two Minor gaps in the `llm.url` gate: credentials survive (`https://user:pw@x.test` resolves and echoes the password in `settings show` and `Debug`), and WHATWG stripping can change the host (`https://a.test\n@evil.test/x` parses to host `evil.test`). Both are consistent with any reparse, but "validated URL" should mean the value that gets stored, not a value the parser silently rewrote.

## What Changes

- `llm.url` validation tightens: reject userinfo (username or password), and reject any string containing whitespace or control characters (raw or escaped) *before* parsing — no silent trimming or stripping.
- `volhv.example.toml` gains one header sentence: unknown-key errors echo key **names**, so secrets never belong in a key name.
- No new settings, no new layers, no CLI surface change.

## Capabilities

### New Capabilities

(none)

### Modified Capabilities

- `settings`: "Fail-fast validation" requirement gains the credential and whitespace/control-character rejection criteria for `url`.

## Impact

- Affected spec: `openspec/specs/settings/spec.md` (one MODIFIED requirement).
- Affected code: `server/src/settings/mod.rs` (`normalized_http_url` + tests), `volhv.example.toml` (comment only).
- Behavior change: configs whose `url` had surrounding/inner whitespace now fail startup (they previously resolved via silent trimming). Intentional — the alternative keeps a checked-≠-stored gap.
