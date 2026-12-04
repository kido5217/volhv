# block-store Specification

## Purpose

Defines how volhv persists conversation content as immutable blocks in an append-only store: what a block carries, how parent edges form the block forest, how history is ordered, and the guarantees that committed content can never change.

## Requirements

### Requirement: Blocks commit append-only
The store SHALL accept blocks through an append operation as its only write; once committed, a block's fields SHALL never be modified or removed — neither through the application interface nor through any other write path against the storage interface, including direct SQL against the database file.

#### Scenario: Appended block is retrievable
- **WHEN** a block is appended
- **THEN** the append succeeds, returns the new block's id, and the block is retrievable by that id

#### Scenario: In-place change is rejected
- **WHEN** any attempt modifies a committed block in place
- **THEN** the attempt fails with an error and the block's stored content is unchanged

#### Scenario: Removal is rejected
- **WHEN** any attempt removes a committed block
- **THEN** the attempt fails with an error and the block remains retrievable

### Requirement: Block content and kind validation
Every block SHALL carry an id, an optional parent, a kind, a JSON payload, a commit time, and an optional provenance slot. The initial kinds are `prompt` and `response`; an append with any other kind SHALL be rejected. A non-JSON or malformed payload SHALL be rejected at append. The store SHALL persist the payload's exact text and return it unchanged.

#### Scenario: Unknown kind rejected
- **WHEN** a commit is attempted with a kind outside the defined set — at draft construction or at append
- **THEN** the attempt fails with an error naming the offending kind and nothing is committed

#### Scenario: Malformed payload rejected
- **WHEN** a block is appended with a payload that is not well-formed JSON
- **THEN** the append fails with an error and nothing is committed

#### Scenario: Payload text round-trips
- **WHEN** a block is appended with a well-formed JSON payload and read back
- **THEN** the retrieved text is byte-identical to what was appended, regardless of key order or number formatting

### Requirement: Provenance slot round-trips exact text
A provenance value supplied with an append SHALL be stored as exact text and returned unchanged under the same round-trip guarantee as the payload; the store SHALL NOT interpret, validate, or normalize its content, and an append without provenance SHALL read back as unset.

#### Scenario: Provenance text round-trips
- **WHEN** a block is appended with a provenance value and read back
- **THEN** the retrieved provenance is byte-identical to what was appended, whatever its JSON shape

#### Scenario: Append without provenance stays unset
- **WHEN** a block is appended with no provenance value
- **THEN** the block reads back with provenance unset

### Requirement: Parent edges form a forest
A block's parent SHALL be either another existing block or absent, and a block without a parent is a root. An append naming a parent that does not exist SHALL be rejected. The store SHALL allow any number of roots, and every block SHALL have exactly one parent chain to its root.

#### Scenario: Dangling parent rejected
- **WHEN** a block is appended naming a parent id that was never committed
- **THEN** the append fails with an error and nothing is committed

#### Scenario: Parentless append creates a root
- **WHEN** a block is appended without a parent
- **THEN** the block is committed as a root and is retrievable

#### Scenario: Independent roots coexist
- **WHEN** two blocks are appended without parents and chains grow from each
- **THEN** all blocks are committed and each chain is navigable without reference to the other

### Requirement: Ancestor path query
The store SHALL, given a block id, return the full chain of blocks from that block up to and including its root, ordered nearest-first.

#### Scenario: Path of a branched chain
- **WHEN** a chain of three blocks is committed and the ancestor path of the deepest block is requested
- **THEN** three blocks are returned in order from deepest to root

#### Scenario: Root path is itself
- **WHEN** the ancestor path of a root block is requested
- **THEN** exactly that block is returned

### Requirement: History order is append order
The truth of commit sequence SHALL be the order in which appends were recorded, never the wall-clock time stored on blocks; stored time is display metadata only.

#### Scenario: Clock skew cannot reorder history
- **WHEN** blocks are appended while the recorded wall-clock time moves backwards
- **THEN** history read in commit-sequence order still reflects the true append order

### Requirement: Unique sortable ids
Each append SHALL assign a fresh id that is unique in the store and never reused. Ids SHALL sort lexicographically by assignment order within one continuous run of the process. The order commits happened is defined solely by the store's history order; id order equals commit order only when appends do not overlap, and no requirement of this system depends on them agreeing.

#### Scenario: Ids sort by assignment order within a run
- **WHEN** several blocks are appended in sequence in one run
- **THEN** sorting their ids yields exactly the assignment order

### Requirement: Store bootstrap and durability
Opening the store for the first time at a location SHALL create the database and its schema there; reopening an existing location SHALL preserve every committed block and require no manual migration step. Committed blocks SHALL survive process restart.

#### Scenario: Fresh location bootstraps
- **WHEN** the store is opened at a location that holds no database yet
- **THEN** the store opens successfully with an empty block set

#### Scenario: Restart preserves blocks
- **WHEN** blocks are committed, the process ends, and the store is opened again at the same location
- **THEN** every committed block is retrievable and still append-only

### Requirement: Store location comes from resolved settings
The store SHALL open the database location provided by the resolved settings and SHALL NOT read configuration or environment variables on its own.

#### Scenario: Configured location is honored
- **WHEN** settings resolve a non-default database location
- **THEN** the store opens at that location and nowhere else
