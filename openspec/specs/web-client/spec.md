# web-client Specification

## Purpose

Defines the browser replica the server itself distributes: same-origin serving of the built page and its pinned CRDT runtime, and the live view of committed blocks and in-flight turns it presents.

## Requirements

### Requirement: Server serves the client and its CRDT runtime
The server SHALL serve the client page and every asset it needs — including the CRDT runtime binary — from its own origin, with no reference to third-party asset hosts. The distributed runtime version SHALL be the one pinned at build time. The HTML entry point SHALL be served with a cache-suppressing directive so a replaced build cannot be shadowed by a cached entry point; content-hashed assets MAY be cached indefinitely.

#### Scenario: Page assets are same-origin
- **WHEN** a browser loads the page from the server
- **THEN** every request it issues, including the CRDT runtime, targets the server's origin

#### Scenario: No external asset host is referenced
- **WHEN** the served page and scripts are inspected
- **THEN** they contain no URL pointing at a third-party CDN

#### Scenario: Replaced build wins over a cached entry point
- **WHEN** the server ships a new build and a browser that loaded the previous one re-requests the page
- **THEN** the entry point is not reused from browser cache and the new build's scripts load

### Requirement: Committed block content comes from a server read surface
The server SHALL expose committed block content for plain HTTP read from its own origin — the full list in stable append order, and lookup by block id — returning each block's exact stored payload text. Block content SHALL NOT be transported inside the document sync stream.

#### Scenario: Fresh load retrieves content
- **WHEN** a page loads against a store with committed blocks
- **THEN** it retrieves every committed block's id, parent, kind, and payload text from the read surface, in order

#### Scenario: Commit retrieves its block
- **WHEN** a replica observes a turn's commit on the sync stream
- **THEN** it fetches that block by id from the read surface and the payload text equals the final streamed text

#### Scenario: Unknown block id
- **WHEN** a read request names a block id the store does not have
- **THEN** the response is a not-found error

### Requirement: Block reads carry committed provenance
The provenance the server commits SHALL be JSON text or unset. Block reads SHALL return each block's provenance as the stored text embedded verbatim under that covenant, and null for a block committed without provenance; SHALL NOT interpret, validate, or normalize it, nor alter any other field; and SHALL fail, not serve altered or escaped output, where a stored value violates the covenant.

#### Scenario: Stored envelope served verbatim
- **WHEN** a response block with a provenance value is read over HTTP (history or by-id)
- **THEN** its provenance field carries the stored text exactly, as the JSON value that was stored, not an escaped string

#### Scenario: Unset provenance reads null
- **WHEN** a prompt block, or a block committed without provenance, is read over HTTP
- **THEN** the provenance field is present and null, and every other field of the response is unchanged

### Requirement: Client declares its build-pinned runtime version
The client SHALL declare the CRDT runtime version it was built with in its sync handshake, and SHALL present a clear error state — not a silently broken view — when the server rejects the handshake for version mismatch.

#### Scenario: Stale cached client surfaces rejection
- **WHEN** a browser runs a cached client bundle whose pinned runtime version differs from the server's
- **THEN** the handshake is rejected and the page shows an error indicating the client is out of date

### Requirement: Committed blocks appear live in every open client
A block committed by the server SHALL appear, in stable append order, in every connected client without reload or user action. Every client SHALL present the full committed history, in stable append order, from first load.

#### Scenario: Two browsers see the same commit
- **WHEN** a turn completes while two browsers have the page open
- **THEN** the new response block becomes visible in both within normal update latency, with no reload

#### Scenario: Fresh load shows full history
- **WHEN** a browser opens the page for the first time against a store with committed blocks
- **THEN** the page lists all committed blocks in order

### Requirement: In-flight turn is rendered transiently
While a turn streams, the client SHALL render the ephemeral text as transient output distinct from committed blocks, SHALL replace it with the committed response block at stream end without duplicating the response, and on a turn failure notification naming that turn SHALL drop the transient output and show a failed state for it.

#### Scenario: Stream transitions to commit
- **WHEN** a page open during a turn reaches stream end
- **THEN** the transient streamed text is replaced by the committed response block and only one copy of the response is shown

#### Scenario: Failed turn surfaces an error state
- **WHEN** a page that was showing a turn's transient text receives a failure notification naming that turn's prompt block
- **THEN** the transient text disappears and the page shows a failed state for that prompt

### Requirement: Context preview read surface
The server SHALL expose a read-only endpoint that, given a block id, returns the assembled ancestor message list produced by the same assembly path real turns use, without invoking the provider or committing anything. The message list SHALL be the pre-prompt, pre-truncation-marker form, and the response SHALL carry the structured dropped count alongside it. An unknown block id SHALL yield the same not-found status the block reads use.

#### Scenario: Preview matches what a turn would send
- **WHEN** a context is previewed at a block and then a real turn is submitted with that block as parent
- **THEN** the provider request's ancestor messages equal the same assembler's output over the previewed list extended by the new prompt as a final user message, plus the truncation marker whenever the live dropped count is non-null (the +1 can push one more ancestor over the cap; the marker never counts against it)

#### Scenario: Preview commits nothing
- **WHEN** any number of previews are requested
- **THEN** the block store and document state are byte-unchanged

#### Scenario: Unknown parent is a 404
- **WHEN** a preview names a block id that was never committed
- **THEN** the endpoint answers with the same 404 semantics as block reads
