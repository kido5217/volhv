# Spec Delta

## ADDED Requirements

### Requirement: Turn context is the ancestor chain of the new prompt
When a turn begins, the server SHALL derive the provider request's
message list from the committed block tree: the chain of blocks from the
turn's prompt block up to and including its root, rendered root-first,
with each prompt block becoming a `user` message and each response block
becoming an `assistant` message. The turn's own prompt SHALL be the
final message. A context read SHALL consult only the committed block
store — never the synced document, never provider-side state.

#### Scenario: Second turn sees the first exchange
- **WHEN** a prompt is submitted with a parent that is a response block
  whose chain contains a first prompt and its response
- **THEN** the provider request's messages are, in order, the first
  prompt as `user`, its response as `assistant`, and the new prompt as
  `user`

#### Scenario: Branch alternatives stay out of context
- **WHEN** a prompt's ancestor chain passes through a block that has
  sibling branches (other children of the same parent, or earlier
  responses under the same prompt)
- **THEN** no block off the prompt's path to root appears in the
  provider request

#### Scenario: Root prompt has no history
- **WHEN** a parentless prompt starts a turn
- **THEN** the provider request's message list is exactly that prompt
  as a single `user` message

#### Scenario: Payload text is served as stored
- **WHEN** the walk maps a block to a message
- **THEN** the message content is that block's committed payload text,
  byte-exact from the store, with no server-side interpretation of it

### Requirement: Context truncation is bounded and marked
The server SHALL bound the assembled context by an ancestor count cap
generous enough that ordinary sessions never reach it. When the cap
forces dropping ancestors, the server SHALL drop from the oldest end and
SHALL place a synthetic leading system message before the kept messages
stating that earlier context was omitted and how many blocks were
dropped. When nothing is dropped, no system message SHALL be added. The
cap SHALL be a server-side constant; no new setting is introduced.

#### Scenario: Overlong chain truncates oldest-first with a marker
- **WHEN** a prompt's ancestor chain exceeds the cap
- **THEN** the request's messages end with the nearest ancestors through
  the turn's prompt, start with a system message naming the omission,
  and contain no more than the cap's worth of ancestor messages

#### Scenario: Ordinary chain carries no marker
- **WHEN** a prompt's ancestor chain fits under the cap
- **THEN** the request's messages contain no system message and the
  full chain

### Requirement: A failed context walk fails the turn
If deriving the context fails — a store error mid-walk or an ancestry
cycle detected by the walk — the server SHALL fail the turn as a turn
failure: every connected replica is notified over the sync surface's
failure notification naming the turn's prompt block, and no response
block is committed. The already-committed prompt block SHALL remain
(append-only), off any path a later turn walks unless adopted.

#### Scenario: Walk error yields failure, not partial context
- **WHEN** the ancestor walk returns an error when the turn begins
- **THEN** the provider is never called for that turn, no response block
  exists, and replicas receive the failure notification naming the
  prompt

### Requirement: Context assembly stores nothing
The assembled message list SHALL be a query-time artifact: nothing the
assembly adds, orders, or trims SHALL be written to the block store or
the synced document. Stored content, tree shape, and provenance SHALL be
exactly what they would be without assembly.

#### Scenario: Assembly leaves no trace
- **WHEN** any number of turns complete against the same chain
- **THEN** the committed blocks, their payloads, and their provenance
  envelopes are unchanged by the assembly that served those turns
