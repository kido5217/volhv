# realtime-sync Specification

## Purpose

Defines how peers synchronize to the server-hosted Loro document: the version-gated WebSocket handshake, version-vector catch-up on join, live broadcast of updates to read-only replicas, and the durability of updates across restarts.

## Requirements

### Requirement: Sync handshake is version-gated
The server SHALL expose a WebSocket sync endpoint whose handshake requires the joining peer to declare its CRDT runtime version. A declared version equal to the server's SHALL be accepted; any other declared version, or a handshake omitting it, SHALL be rejected with the connection closed before any document data is sent.

#### Scenario: Mismatched version rejected
- **WHEN** a peer connects and declares a CRDT runtime version different from the server's
- **THEN** the server closes the connection without sending any document update

#### Scenario: Matching version accepted
- **WHEN** a peer connects and declares the server's CRDT runtime version
- **THEN** the handshake completes and the peer begins receiving document data

#### Scenario: Versionless handshake rejected
- **WHEN** a peer connects and sends document frames before declaring a version
- **THEN** the server closes the connection without sending any document update

### Requirement: Joining peers converge by version vector
After a successful handshake, the server SHALL send document data sufficient to converge the peer onto its current state — whether the peer starts empty or reconnects after a gap. Because Loro import is convergent, delivering data the peer already holds is permissible; delivering less than the gap is not.

#### Scenario: Empty peer receives full state
- **WHEN** a peer with an empty document completes the handshake
- **THEN** the server sends updates that, applied, equal the server's current document state

#### Scenario: Reconnecting peer receives the gap
- **WHEN** a peer declares a version vector missing only the most recent changes
- **THEN** the server sends updates covering the missing range (and no less), and the peer's state matches the server's

### Requirement: Replicas receive live updates and send gated opinions
After catch-up, the server SHALL push every subsequent locally-produced document update to every connected, version-matched peer. Peers SHALL NOT be granted free document write access: an update frame from a peer is accepted only through the opinion write-back lane's container gate, and any update the gate rejects as touching a non-opinion container SHALL be treated as a protocol violation closing that connection.

#### Scenario: Live update reaches all peers
- **WHEN** the server commits a document update while two peers are connected
- **THEN** both peers receive the update and their document states match the server's

#### Scenario: Peer-sent update frame rejected
- **WHEN** a connected peer sends a frame carrying a document update that touches block order, block parents, or any container outside the opinion allow-list
- **THEN** the server applies nothing and closes that peer's connection

#### Scenario: Gate-accepted opinion update reaches peers
- **WHEN** a connected peer sends a frame carrying a document update confined to opinion containers and schema-valid
- **THEN** the server persists and relays it to every connected peer and no connection is closed

### Requirement: Turn failures during a peer's gap are replayed at join
The server SHALL record each turn-failure notification (design D6 code `3`) in memory as it broadcasts it, keeping at least the 32 most recent distinct prompt ids, and SHALL replay every recorded failure as a code `3` frame to each peer that completes the handshake, immediately after that peer's catch-up update frame. The replay window is bounded and in-memory: a server restart clears it, and no failure notification is promised beyond the window.

#### Scenario: Reconnecting peer learns a missed failure
- **WHEN** a turn fails while a peer is disconnected and that peer then completes a fresh handshake
- **THEN** the peer receives its catch-up update followed by a code `3` frame naming the failed turn's prompt block id, without any further client action

#### Scenario: The window is bounded, not durable
- **WHEN** a server that had recorded failures restarts and a peer joins
- **THEN** the join replays no earlier failures, and only failures broadcast after the restart are replayed to later joins

### Requirement: Document updates survive restart
Every document update the server produces from a block commit SHALL be persisted in the same database transaction as the block row it accompanies, and SHALL be replayed into the document when the server starts. A restarted server SHALL hand joining peers a document state identical to the one the pre-restart server held.

#### Scenario: Restart loses nothing
- **WHEN** the server commits a block, stops, restarts, and a fresh peer joins
- **THEN** the peer's converged document state includes the committed block's document changes

#### Scenario: Half-committed turn leaves nothing
- **WHEN** the process dies during a stream whose block row and update were not committed
- **THEN** after restart the document and the block store agree, with no orphan update or partial block

### Requirement: Server boots the sync surface from resolved settings
The server SHALL start through a `serve` command that resolves settings, opens the block store, rebuilds the document from persisted updates, and binds the sync endpoint and web surfaces to the resolved listen address. Startup SHALL fail fast on invalid settings or an unusable store without binding any port.

#### Scenario: Serve boots the surface
- **WHEN** `volhv serve` runs with valid settings against an openable store
- **THEN** the process binds the resolved listen address, accepts a sync handshake, and serves the web surface

#### Scenario: Unusable store fails boot
- **WHEN** `serve` starts with a database that cannot be opened or migrated
- **THEN** startup fails with an error and no port is bound

### Requirement: Joins are refused while the document needs recovery
If recovering the live document from a failed commit itself fails, the server SHALL treat the document as untrusted until the process restarts: it SHALL refuse sync handshakes that complete (severing with a code `2` `err` frame) and refuse further block commits, and it SHALL NOT export updates from a document that could carry placements no block row backs. HTTP block reads SHALL continue to answer from the persisted log exactly.

#### Scenario: Join attempt against a recovery-required server
- **WHEN** the server is in the recovery-required state and a peer completes a hello handshake
- **THEN** the peer receives a code `2` `err` frame and the connection closes, and no catch-up update is sent

#### Scenario: Server enters recovery while a join is queued
- **WHEN** a peer's join is waiting behind an in-flight commit and that commit enters the recovery-required state before the join proceeds
- **THEN** the join is refused exactly like a join against an already-frozen server (code `2` `err`, close), and the untrusted document is never exported
