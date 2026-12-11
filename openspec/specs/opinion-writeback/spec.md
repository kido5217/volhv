# opinion-writeback Specification

## Purpose

Defines the gated document write path by which peers author opinion state: speculative-import outcome validation, the container allow-list gate, shape-only schema validation, server-enforced bounds, block-independent persistence, and idempotent relay with the echo as commit ack.

## Requirements

### Requirement: Malformed peer update frames are severed, never persisted
The server SHALL apply each peer document update frame first to a speculative copy of the document and inspect the import **outcome**. A frame whose import fails, leaves operations pending on missing dependencies, or rolls operations back SHALL close the connection as a protocol violation; its bytes reach no update log and no peer. A valid frame applying zero operations (all already known — a benign resend) SHALL be dropped inertly: no persist, no relay, no close.

#### Scenario: Garbage frame severed and never persisted
- **WHEN** a peer sends a frame that does not decode, depends on operations the server never accepted, or imports with rolled-back operations
- **THEN** the connection is closed and the frame's bytes appear in no update log row and in no peer's state

#### Scenario: Duplicate frame is inert
- **WHEN** a peer resends an update whose operations the server already holds
- **THEN** the frame changes nothing, persists nothing, relays nothing, and the connection stays open

### Requirement: The opinion lane refuses an untrusted document
While the document is in its recovery-required state, the server SHALL sever peer update frames as protocol violations, importing, persisting, and relaying nothing — the posture that already refuses block commits and sync handshakes extends to the opinion lane unchanged. This check precedes every other lane outcome: while recovery is required, no frame is dropped inertly and none is answered with an error frame.

#### Scenario: Opinion frame during recovery is severed
- **WHEN** a peer sends an opinion update frame while the document requires recovery
- **THEN** the connection is closed and the frame is imported into no document, persisted in no log, and relayed to no peer

### Requirement: Peer document updates are accepted only within opinion containers
A frame whose import fully applies but has an observable effect on any container outside the opinion allow-list SHALL be a protocol violation closing the connection with nothing applied or relayed. A fully-applied operation with no observable effect takes the merge-loser posture (see scenario). Fully-applied updates confined to opinion containers SHALL proceed to schema validation.

#### Scenario: Content-container write severed
- **WHEN** a peer sends an update that would change block order, block parents, or any container not on the opinion allow-list
- **THEN** no part of the update is applied or relayed and the peer's connection is closed

#### Scenario: Opinion-only write accepted
- **WHEN** a peer sends an update touching only opinion containers
- **THEN** it is applied on the server and every connected peer receives it, including the author's own other connections

#### Scenario: Mixed update applies nothing
- **WHEN** a single update touches both an opinion container and a non-opinion container with observable effect on the latter
- **THEN** it is severed whole, as a content-container write, with no partial application anywhere

#### Scenario: Zero-effect touch of a non-opinion container follows the merge-loser posture
- **WHEN** a fully-applied frame's only effect outside the allow-list is an operation that is zero-effect against the state it merges into (a write of the value that state already carries)
- **THEN** the frame is indistinguishable from a merge loser at the public surface, proceeds to schema validation, and a schema-valid frame is persisted and relayed — taking exactly a lane merge loser's posture: the recorded operation reproduces that already-accepted value wherever the log replays against the concurrent accepted write, and it holds no power over any later fold beyond its own (lamport, peer) fold rank — the same bound a persisted loser (which this spec mandates persisting) carries: fold outcomes are identical to the record-free history whenever every third write ranks strictly above the recorded operation in Loro's (lamport, peer) order, and only a concurrent lower-ranked write can lose to it

### Requirement: Entry schema validation rejects by shape only
For gate-accepted updates, every created or modified entity entry SHALL be checked against the canonical shapes for required fields and their types, with the serialized entry bounded in size; unknown extra fields SHALL be ignored, not rejected. A shape failure SHALL reject the frame with an error frame naming the violation, without severing the connection. The server SHALL NOT reject an update for the meaning of title, order, or tombstone values.

#### Scenario: Extra fields pass through
- **WHEN** a peer authors a session entry carrying an unknown extra field
- **THEN** the write is accepted, the field is relayed verbatim, and the server never inspects it

#### Scenario: Malformed entry rejected without severing
- **WHEN** a peer authors an entity entry missing a required field or with a wrong-typed required field
- **THEN** the update is not applied or relayed, the peer receives an error frame naming the schema violation, and the connection stays open for later frames

### Requirement: Entity references are validated structurally, never semantically
Session tips SHALL be checked only for being null or naming an existing block; project paths SHALL be checked only for component-wise containment under a declared root (no `.` or `..` components; a sibling with a look-alike name prefix is not containment) and for uniqueness among live untombstoned projects, enforced under the commits guard; a session's project reference SHALL be an id string with no existence requirement. No other value in an opinion entry SHALL be inspected by the server.

#### Scenario: Dangling project reference tolerated
- **WHEN** a session entry names a project id that has no project entry
- **THEN** the write is accepted and relayed (clients render the orphan), because the check is referential shape, not meaning

#### Scenario: Meaning is never judged
- **WHEN** a title, name, or tombstone value is absurd, empty, or contradictory by human standards
- **THEN** the write is accepted exactly as any well-shaped value would be

### Requirement: The opinion lane carries server-enforced bounds
Each connection's document write lane SHALL be bounded: an update frame larger than the frame bound SHALL be closed before document work, and connections exceeding the write-rate bound SHALL be closed as protocol violations. Bounds are server-side constants at LAN-interactive scale.

#### Scenario: Flooding write lane closes the connection
- **WHEN** a peer sends opinion frames past the rate bound
- **THEN** the server closes that connection and every other peer is unaffected

### Requirement: Accepted opinion updates persist independently of blocks
Every accepted opinion update SHALL be durably stored in the document update log without any accompanying block row, and a server restart SHALL replay it so reconnecting clients receive session and project state exactly as it was when written.

#### Scenario: Restart preserves sessions
- **WHEN** a project, session, split, and rename are authored, then the server restarts
- **THEN** a freshly joining client's catch-up update contains the full entity state, with zero block rows created by those operations

### Requirement: Relayed opinion updates converge idempotently
The server SHALL relay every accepted opinion update to all connected peers, including the author's own other connections — the relay echo serves as the write's commit ack. Replay of the same update SHALL be inert, and an opinion operation the server never accepted SHALL never exist in any syncing document (clients stage optimistic writes outside the syncing doc until ack).

#### Scenario: Author's other tab sees the split
- **WHEN** a user splits a session in one tab and has a second tab open
- **THEN** both tabs converge to the same tree with exactly one new session entry, and no duplicate entries appear from the optimistic plus relayed application
