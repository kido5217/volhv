# Spec Delta

## Purpose

Defines project state as a graph of immutable query/response blocks organized into a main dialog and forked branches, including forms, grafting, and the rule by which prior work becomes LLM context. The **main dialog** (short: trunk) is the project's one root dialog; the **project root** is its beginning, so every block's ancestor path starts on the trunk and may dive into one branch chain.

## ADDED Requirements

### Requirement: Block is the unit of record
Every query and its response SHALL be persisted as one block identified by a stable id, carrying the prompt, the response, and provenance. A response stream ends in a terminal state — completed or cancelled; at that instant the block becomes committed, and a committed block's stored content SHALL never change.

#### Scenario: Block survives reload
- **WHEN** a query's stream reaches its terminal state and the operator later reopens the project from any device
- **THEN** the block appears with its stored response and provenance

#### Scenario: Content is immutable after commitment
- **WHEN** any operation attempts to alter the stored prompt or response text of a committed block
- **THEN** no such operation exists or is accepted

#### Scenario: Interrupted stream commits once
- **WHEN** a response stream reaches a terminal state (completed or cancelled)
- **THEN** exactly one block is committed, containing the partial-or-full response and its terminal state

### Requirement: Blocks accumulate forms
A block MAY have additional forms, each an immutable alternative response created by re-querying the same block. Each form SHALL carry its own provenance (model, timestamp, usage); a block's provenance means its active form's. Exactly one form SHALL be active; the active form is what every downstream reader (display, context assembly, export) sees as that block's content.

#### Scenario: Regeneration adds a form
- **WHEN** the operator regenerates a block
- **THEN** a new immutable form is created and becomes active, and every previously stored form is unchanged

#### Scenario: Active-form switch is durable
- **WHEN** the operator pins an older form and later resumes the project on another device
- **THEN** the pinned form is the active one everywhere

### Requirement: Project has one main dialog
Each project SHALL have exactly one main dialog: an ordered list of blocks. New queries append blocks to its end. Order and attachment decisions are durable state, not browser-local.

#### Scenario: Append to trunk
- **WHEN** a query is issued with no branch focused
- **THEN** the resulting block is appended after the current last block of the main dialog

### Requirement: Branches fork from blocks
Any committed block SHALL be able to seed a new branch, which is an ordered list of blocks beginning with the seed block itself — referenced, never copied. A branch MAY in turn seed further branches. The seed keeps one identity everywhere it is visible; only grafting creates new blocks.

#### Scenario: Fork a branch
- **WHEN** the operator branches from a block
- **THEN** a new dialog appears seeded by that same block (same id, same content), and the parent dialog is unchanged

#### Scenario: Branch deletion cannot damage the seed
- **WHEN** a branch is deleted
- **THEN** the seed block and every other branch's view of it remain intact

### Requirement: Branch deletion prunes its subtree
Deleting a branch SHALL also delete every branch seeded from a block reached only through the deleted branch (cascade). Blocks shared with a surviving dialog — the seed of the deleted branch above all — SHALL remain, and a block grafted into the main dialog SHALL never be affected by deleting where it came from.

#### Scenario: Nested branch deletion cascades
- **WHEN** the operator deletes branch V1 that contains a block which seeded branch V2
- **THEN** V2 is deleted together with V1, while the seed, the main dialog, and all other branches are untouched

### Requirement: Work grafts into the main dialog as a new block
A committed block in any branch SHALL be promotable ("grafted") into the main dialog as a NEW block whose content mirrors the source block's **active form** and whose provenance records the source block id. The source branch and its blocks are unaffected, and deleting the source branch later SHALL NOT affect the grafted block.

#### Scenario: Graft promotes self-sufficient work
- **WHEN** the operator grafts a branch block into the main dialog
- **THEN** a new block appears at the end of the main dialog referencing its source, and the trunk's future context includes it while excluding the branch's history

#### Scenario: Streaming blocks cannot be grafted
- **WHEN** graft is attempted on a block whose response is still streaming
- **THEN** the operation is rejected until the block is committed

### Requirement: Context is the ancestor path at active forms
A query associated with a block SHALL receive as its conversation context exactly the committed blocks on the unique path from the project root to that block, each rendered as its active form, in order. Blocks in sibling or unselected branches SHALL NOT contribute.

#### Scenario: Deep branch inherits the spine
- **WHEN** a query runs in a branch that forked from the main dialog at block B
- **THEN** the context contains the main-dialog blocks up to B followed by the branch's own blocks, each as its active form

#### Scenario: Non-active forms stay out
- **WHEN** a block on the path has three forms and the second is active
- **THEN** only the second form's response appears in the assembled context

#### Scenario: Cancelled block participates as committed
- **WHEN** context is assembled through a block whose stream was cancelled mid-response
- **THEN** that block's committed partial response is included like any other block's
