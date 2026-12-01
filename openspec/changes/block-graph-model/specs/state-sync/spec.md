# Spec Delta

## Purpose

Keeps all project state authoritative on the server so browsers are disposable: any browser can be closed, replaced, or relocated to another host at any instant — including mid-stream — without loss.

## ADDED Requirements

### Requirement: Server is the single authority
All project state SHALL be held and persisted by the server, including the list of projects itself. Browsers SHALL hold only synchronized copies and SHALL require nothing of them for durability: closing every browser, or restarting the server process, loses no committed state.

#### Scenario: Everything survives total client loss
- **WHEN** all browsers are closed and the server restarts
- **THEN** every committed block, branch, ordering, and focus state is recoverable exactly

#### Scenario: Fresh browser lists every project
- **WHEN** a browser with no local state connects
- **THEN** every project on the server is listed before any project is opened

#### Scenario: Work continues while all browsers are away
- **WHEN** a response stream is running and every browser disconnects
- **THEN** the stream completes and its block is committed as if clients had watched

### Requirement: Sessions teleport between hosts
A browser opening on any host with no prior local state SHALL receive the complete current state of a project — content, structure, and the last recorded focus position (viewed branch, focused block) — without any export, pairing, or migration step.

#### Scenario: Close on host1, open on host2
- **WHEN** the operator closes the only browser on host1 and opens a browser on host2
- **THEN** all blocks and branches are present and the view is positioned at the same branch and focused block last used

### Requirement: Streams are resumable mid-response
If a browser disconnects while a response is streaming, a replacement browser connecting mid-stream SHALL first receive the portion already produced and then continue receiving the remainder until completion.

#### Scenario: Handoff mid-stream
- **WHEN** browser1 closes halfway through a streamed response and browser2 opens
- **THEN** browser2 shows the already-produced text immediately and continues streaming the rest to the same final block

### Requirement: Reconnecting clients converge
A client that was disconnected, offline, or newly launched SHALL converge to the server's current state by synchronizing against what it already has; partial gaps are filled without full re-download being required for correctness.

#### Scenario: Gap fill after sleep
- **WHEN** a laptop sleeps during server-side changes and wakes with its browser still open
- **THEN** the next sync converges both sides: server-side changes arrive, and any opinion edits the client had buffered before sleeping are merged, not discarded

### Requirement: Concurrent view-opinions merge
When several connected browsers change view-level state (focus, active-form pins, ordering, branch structure) at the same time, all changes SHALL converge to one identical state on every client and on the server, with block content never overwritten by a merge.

#### Scenario: Simultaneous pins
- **WHEN** two browsers pin different forms of the same block at nearly the same time
- **THEN** both settle on the same single active form and no form content is altered or lost

### Requirement: Single-operator namespace
The server SHALL expose exactly one namespace of projects with no user accounts, registration, or per-user partitioning of state.

#### Scenario: No accounts exist
- **WHEN** the system is used as designed
- **THEN** no login, signup, or user selector is required, and all projects belong to the one namespace
