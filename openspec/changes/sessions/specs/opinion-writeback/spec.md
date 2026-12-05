# Spec Delta

## ADDED Requirements

### Requirement: Peer document updates are accepted only within opinion containers
The server SHALL accept document update frames from connected peers and
apply each first to a speculative copy of the document. If applying the
update changes any container outside the opinion allow-list (project and
session entries and their display orders), the server SHALL apply
nothing — to the speculative copy's live counterpart or to any peer —
and SHALL treat that frame as a protocol violation closing the
connection. Updates confined to opinion containers SHALL be accepted.

#### Scenario: Content-container write severed
- **WHEN** a peer sends an update that would change block order, block
  parents, or any container not on the opinion allow-list
- **THEN** no part of the update is applied or relayed and the peer's
  connection is closed

#### Scenario: Opinion-only write accepted
- **WHEN** a peer sends an update touching only opinion containers
- **THEN** it is applied on the server and every connected peer receives
  it, including the author's own other connections

#### Scenario: Mixed update applies nothing
- **WHEN** a single update touches both an opinion container and a
  non-opinion container
- **THEN** it is severed whole, as a content-container write, with no
  partial application anywhere

### Requirement: Entry schema validation rejects by shape only
For gate-accepted updates, every created or modified entity entry SHALL
be checked for required fields and their types; unknown extra fields
SHALL be ignored, not rejected. A shape failure SHALL reject the frame
with an error frame naming the violation, without severing the
connection. The server SHALL NOT reject an update for the meaning of
title, order, or tombstone values.

#### Scenario: Extra fields pass through
- **WHEN** a peer authors a session entry carrying an unknown extra
  field
- **THEN** the write is accepted, the field is relayed verbatim, and the
  server never inspects it

#### Scenario: Malformed entry rejected without severing
- **WHEN** a peer authors an entity entry missing a required field or
  with a wrong-typed required field
- **THEN** the update is not applied or relayed, the peer receives an
  error frame naming the schema violation, and the connection stays
  open for later frames

### Requirement: Entity references are validated structurally, never semantically
Session tips SHALL be checked only for being null or naming an existing
block; project paths SHALL be checked only for lying under a declared
root; a session's project reference SHALL be an id string with no
existence requirement. No other value in an opinion entry SHALL be
inspected by the server.

#### Scenario: Dangling project reference tolerated
- **WHEN** a session entry names a project id that has no project entry
- **THEN** the write is accepted and relayed (clients render the
  orphan), because the check is referential shape, not meaning

#### Scenario: Meaning is never judged
- **WHEN** a title, name, or tombstone value is absurd, empty, or
  contradictory by human standards
- **THEN** the write is accepted exactly as any well-shaped value would
  be

### Requirement: Accepted opinion updates persist independently of blocks
Every accepted opinion update SHALL be durably stored in the document
update log without any accompanying block row, and a server restart
SHALL replay it so reconnecting clients receive session and project
state exactly as it was when written.

#### Scenario: Restart preserves sessions
- **WHEN** a project, session, split, and rename are authored, then the
  server restarts
- **THEN** a freshly joining client's catch-up update contains the full
  entity state, with zero block rows created by those operations

### Requirement: Relayed opinion updates converge idempotently
The server SHALL relay every accepted opinion update to all connected
peers, including the author's own connections. Overlap between a peer's
optimistic local state and relayed updates SHALL resolve by document
convergence, and replay of the same update SHALL be inert.

#### Scenario: Author's other tab sees the split
- **WHEN** a user splits a session in one tab and has a second tab open
- **THEN** both tabs converge to the same tree with exactly one new
  session entry, and no duplicate entries appear from the optimistic
  plus relayed application
