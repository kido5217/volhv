# context-assembly Specification

## Purpose

Defines how the server derives a turn's conversation context from the committed block tree — the ancestor walk, root-first ordering, kind-to-role mapping, payload decoding, the bounded truncation rule, and the failure semantics when a walk fails.

## Requirements

### Requirement: Turn context is the ancestor chain of the new prompt
When a turn begins, the server SHALL derive the provider request's message list from the committed block tree: the chain of blocks from the turn's prompt block up to and including its root, rendered root-first, with each prompt block becoming a `user` message and each response block becoming an `assistant` message. The turn's own prompt SHALL be the final message. A context read SHALL consult only the committed block store — never the synced document, never provider-side state.

#### Scenario: Second turn sees the first exchange
- **WHEN** a prompt is submitted with a parent that is a response block whose chain contains a first prompt and its response
- **THEN** the provider request's messages are, in order, the first prompt as `user`, its response as `assistant`, and the new prompt as `user`

#### Scenario: Branch alternatives stay out of context
- **WHEN** a prompt's ancestor chain passes through a block that has sibling branches (other children of the same parent, or earlier responses under the same prompt)
- **THEN** no block off the prompt's path to root appears in the provider request

#### Scenario: Root prompt has no history
- **WHEN** a parentless prompt starts a turn
- **THEN** the provider request's message list is exactly that prompt as a single `user` message

#### Scenario: Payload text is served as committed
- **WHEN** the walk maps a block to a message
- **THEN** the message content is the text recorded in the block's committed payload envelope, exactly as committed — no editing, trimming, or re-encoding of that text

### Requirement: Context truncation is bounded and marked
The server SHALL bound the assembled context by a count cap over block messages including the turn's own prompt — generous enough that ordinary sessions never reach it. The cap SHALL be a server-side constant, not a setting, and the truncation marker SHALL NOT count against it. On truncation the server SHALL drop from the oldest end and prepend a synthetic system message stating the omission and the dropped count; when nothing is dropped, no marker SHALL appear.

#### Scenario: Overlong chain truncates oldest-first with a marker
- **WHEN** a prompt's ancestor chain exceeds the cap
- **THEN** the request's messages end with the turn's prompt, start with a system message naming the omission, contain at most the cap's worth of block-messages plus that one marker, and hold the nearest ancestors

#### Scenario: Ordinary chain carries no marker
- **WHEN** a prompt's ancestor chain fits under the cap
- **THEN** the request's messages contain no system message and the full chain

### Requirement: A failed context walk fails the turn
If deriving the context fails — a store error mid-walk, an ancestry cycle, a chain ending at a parent no block commits, or a payload whose envelope yields no text — the server SHALL fail the turn: every connected replica is notified over the sync surface's failure notification naming the turn's prompt block, and no response block is committed. The already-committed prompt block SHALL remain (append-only), off any path a later turn walks unless adopted.

#### Scenario: Walk error yields failure, not partial context
- **WHEN** the ancestor walk returns an error when the turn begins
- **THEN** the provider is never called for that turn, no response block exists, and replicas receive the failure notification naming the prompt

#### Scenario: Textless payload yields failure, not a skip
- **WHEN** a block on the walked path carries a committed payload whose envelope has no text value
- **THEN** the turn fails the same way — no provider call, no response block, failure notification — and the block is not silently omitted

#### Scenario: Dangling parent fails the turn
- **WHEN** the walked chain ends at a block whose `parent_id` names no committed block — a shape plantable only out of band, since the walk itself stops there without error
- **THEN** the turn fails with the same notification and commit shape, and the shortened chain is not sent to the provider

### Requirement: Context assembly stores nothing
The assembled message list SHALL be a query-time artifact: nothing the assembly adds, orders, or trims SHALL be written to the block store or the synced document. Stored content, tree shape, and provenance SHALL be exactly what they would be without assembly.

#### Scenario: Assembly leaves no trace
- **WHEN** any number of turns complete against the same chain
- **THEN** the committed blocks, their payloads, and their provenance envelopes are unchanged by the assembly that served those turns
