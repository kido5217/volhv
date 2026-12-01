# Tasks

## 1. Gate

- [x] 1.1 `normalized_http_url`: pre-parse reject on `is_whitespace() || is_control()`; post-parse reject on non-empty `username()` / present `password()`; verify tests — `url = "https://user:SENTINEL-UI@x.test"` fails naming `llm.url` without echoing the credential; `url = " https://x.test/v1 "` (padded) and `url = "https://a\tb.test"` now FAIL (replacing the old silent-trim acceptance, whose test is rewritten to assert rejection); `url = "https://a.test\\n@evil.test/x"` (escaped control char) fails and never yields `evil.test`; plain `https://x.test/v1` still stores unchanged.

## 2. Example file

- [x] 2.1 `volhv.example.toml` header: add one bullet — key names are echoed in config-error messages, so secrets belong only in values (e.g. `key`), never in key names; verify: `cargo run -- --config volhv.example.toml settings show` still prints the redacted trio.

## 3. Close-out

- [x] 3.1 `nix develop --command bash -c 'cargo fmt --check && cargo build && cargo test && cargo clippy --workspace --all-targets -- -D warnings'` green; `openspec validate settings-url-hardening --strict` valid; binary probes: userinfo url exit 1 no echo; padded url exit 1; valid url exit 0 unchanged.

## Workflow follow-up

- Review gate before merge (operator-level AGENTS policy); PR, squash-merge.
