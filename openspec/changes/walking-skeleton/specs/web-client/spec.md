# Spec Delta

## Purpose

Defines the browser replica the server itself distributes: same-origin serving of the built page and its pinned CRDT runtime, and the live view of committed blocks and in-flight turns it presents.

## ADDED Requirements

### Requirement: Server serves the client and its CRDT runtime
The server SHALL serve the client page and every asset it needs — including the CRDT runtime binary — from its own origin, with no reference to third-party asset hosts. The distributed runtime version SHALL be the one pinned at build time.

#### Scenario: Page assets are same-origin
- **WHEN** a browser loads the page from the server
- **THEN** every request it issues, including the CRDT runtime, targets the server's origin

#### Scenario: No external asset host is referenced
- **WHEN** the served page and scripts are inspected
- **THEN** they contain no URL pointing at a third-party CDN

### Requirement: Client declares its build-pinned runtime version
The client SHALL declare the CRDT runtime version it was built with in its sync handshake, and SHALL present a clear error state — not a silently broken view — when the server rejects the handshake for version mismatch.

#### Scenario: Stale cached client surfaces rejection
- **WHEN** a browser runs a cached client bundle whose pinned runtime version differs from the server's
- **THEN** the handshake is rejected and the page shows an error indicating the client is out of date

### Requirement: Committed blocks appear live in every open client
A block committed by the server SHALL appear, in stable append order, in every connected client without reload or user action.

#### Scenario: Two browsers see the same commit
- **WHEN** a turn completes while two browsers have the page open
- **THEN** the new response block becomes visible in both within normal update latency, with no reload

#### Scenario: Fresh load shows full history
- **WHEN** a browser opens the page for the first time against a store with committed blocks
- **THEN** the page lists all committed blocks in order

### Requirement: In-flight turn is rendered transiently
While a turn streams, the client SHALL render the ephemeral text as transient output distinct from committed blocks, and SHALL replace it with the committed response block at stream end without duplicating the response.

#### Scenario: Stream transitions to commit
- **WHEN** a page open during a turn reaches stream end
- **THEN** the transient streamed text is replaced by the committed response block and only one copy of the response is shown
