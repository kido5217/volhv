# Spec Delta

## REMOVED Requirements

### Requirement: Replicas receive live updates and send none
Reason: the opinion write-back lane grants peers conditional, gated
document write access; the blanket title and body no longer describe the
system.
Migration: replaced verbatim by "Replicas receive live updates and send
gated opinions" below; both baseline scenarios carry over unchanged in
name and remaining meaning.

## ADDED Requirements

### Requirement: Replicas receive live updates and send gated opinions
After catch-up, the server SHALL push every subsequent locally-produced
document update to every connected, version-matched peer. Peers SHALL
NOT be granted free document write access: an update frame from a peer
is accepted only through the opinion write-back lane's container gate,
and any update the gate rejects as touching a non-opinion container
SHALL be treated as a protocol violation closing that connection.

#### Scenario: Live update reaches all peers
- **WHEN** the server commits a document update while two peers are
  connected
- **THEN** both peers receive the update and their document states match
  the server's

#### Scenario: Peer-sent update frame rejected
- **WHEN** a connected peer sends a frame carrying a document update
  that touches block order, block parents, or any container outside the
  opinion allow-list
- **THEN** the server applies nothing and closes that peer's connection

#### Scenario: Gate-accepted opinion update reaches peers
- **WHEN** a connected peer sends a frame carrying a document update
  confined to opinion containers and schema-valid
- **THEN** the server persists and relays it to every connected peer and
  no connection is closed
