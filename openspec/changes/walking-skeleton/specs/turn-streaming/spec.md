# turn-streaming Specification

## Purpose

Defines the lifecycle of a generation turn: prompt submission, ephemeral streaming of the response to all replicas without persisting intermediate text, and the atomic end-of-stream commit of the response block with its document update.

## ADDED Requirements

### Requirement: Prompt submission starts a turn
The server SHALL accept a prompt submission carrying text and an optional parent block reference; a submission without a parent SHALL commit the prompt as a root block. The prompt SHALL be committed as a block immediately, and the configured scripted response SHALL begin. Committed prompt blocks SHALL appear to replicas like any other block commit.

#### Scenario: Prompt commits at submission
- **WHEN** a prompt is submitted against an existing parent block
- **THEN** a prompt block is committed under that parent and replicas receive it while the response is still streaming

#### Scenario: Parentless prompt starts a root
- **WHEN** a prompt is submitted with no parent against an empty store
- **THEN** the prompt commits as a root block and its response streams normally

### Requirement: Invalid submissions commit nothing
A prompt submission naming a parent that does not exist SHALL be rejected not-found; an empty or malformed submission SHALL be rejected bad-request. Neither outcome SHALL commit any block or start a turn.

#### Scenario: Invalid submission commits nothing
- **WHEN** a prompt is submitted with a parent id the store does not have, or with empty text, or a body that fails to parse
- **THEN** the request is rejected (not-found for unknown parent, bad-request for empty or malformed body) and the block store is unchanged

### Requirement: Streamed text fans out ephemerally
While a turn is streaming, the server SHALL make the response's cumulative text so far available to every connected peer through an ephemeral channel that is never persisted and carries no edit history. Each peer SHALL always be able to read the latest cumulative text for the in-flight turn, in any arrival order.

#### Scenario: Subscribers see the text grow
- **WHEN** a turn is mid-stream and a peer is connected
- **THEN** the peer observes the in-flight turn's text grow until the stream ends

#### Scenario: Ephemeral text leaves no trace
- **WHEN** a completed turn's ephemeral entries have expired or been removed
- **THEN** no intermediate streamed text exists in the database or the document history — only the committed block

### Requirement: Mid-stream joiners recover partial text
A peer that joins while a turn is streaming SHALL receive the in-flight turn's current cumulative text as part of joining, and SHALL continue to receive its growth, without the server persisting anything on its behalf.

#### Scenario: Reload during generation
- **WHEN** a browser reloads while a turn is mid-stream
- **THEN** the reloaded page shows the partial text accumulated so far and keeps receiving growth

### Requirement: Stream end commits one block atomically
At successful stream end the server SHALL commit, in a single database transaction, the response block (full text, parented to the turn's prompt block) and the document update that places it, then broadcast the commit and clear the turn's ephemeral entries. Replicas SHALL thereafter render the response from the committed block, not the ephemeral stream; the committed update SHALL reach a replica before that turn's ephemeral entry is removed from it.

#### Scenario: Completed turn commits once
- **WHEN** a scripted response finishes streaming
- **THEN** exactly one response block row exists with the full text, its document update is persisted in the same transaction, and replicas show the committed response block

#### Scenario: Committed text equals streamed text
- **WHEN** a turn completes
- **THEN** the committed response block's text equals the final cumulative text the ephemeral channel carried

### Requirement: Failed streams commit no response block
If the provider stream fails or is cancelled before completion, the server SHALL commit no response block, SHALL promptly remove the turn's ephemeral entries (TTL expiry is the backstop, not the mechanism), and SHALL notify every connected replica of the failure over the sync surface's failure notification, which names the failed turn's prompt block. The prompt block already committed SHALL remain (content is append-only).

#### Scenario: Aborted stream leaves only the prompt
- **WHEN** a scripted response configured to abort at a set point runs
- **THEN** no response block exists, replicas stop seeing growth for that turn, and every connected replica has received a failure notification naming the turn's prompt block

### Requirement: One turn in flight at a time
The server SHALL process at most one generation turn at a time. A prompt submitted while a turn is in flight SHALL be rejected with a busy indication and SHALL commit nothing.

#### Scenario: Concurrent prompt rejected
- **WHEN** a second prompt is submitted while a first turn is still streaming
- **THEN** the second submission is rejected, no prompt block is committed for it, and the first turn continues uninterrupted

### Requirement: Shutdown drain stops accepting turns before closing
After the server receives its shutdown signal, while it still listens, `POST /turn` SHALL refuse new submissions with a shutdown indication and SHALL commit nothing; a turn already in flight SHALL be given until the end of the drain window to land its commit.

#### Scenario: Submission during the drain window
- **WHEN** a prompt is submitted after the shutdown signal but before the listener closes
- **THEN** the submission is refused with a shutdown indication, no prompt block is committed for it, and a turn already in flight gets the window to commit its response

### Requirement: An accepted turn completes even if the submitter disconnects
Once a `POST /turn` submission has claimed the single in-flight slot, the server SHALL commit the prompt block and run the turn to completion regardless of whether the submitting connection is still alive: neither the commit nor the release of the slot SHALL be placed on an execution path the client can cancel by disconnecting before the response is delivered.

#### Scenario: Disconnect during prompt commit
- **WHEN** the submitting client disconnects while the prompt's commit is still in progress, and after that turn completes another client submits a prompt
- **THEN** the first prompt is committed and its turn completes, and the second submission is accepted rather than rejected busy (a leaked busy slot would reject every later submission for the life of the process)
