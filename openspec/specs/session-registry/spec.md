# session-registry Specification

## Purpose

Defines the client-authored session model carried as synced opinions: project and session entities with their display order, the split/tip/tombstone semantics that keep the block tree the only conversation truth, server-side path confinement, and the inspector surface that makes the model visible.

## Requirements

### Requirement: Projects and sessions are client-authored opinions
The synced document SHALL provide named opinion containers holding projects (`{name, path}`) and sessions (`{project, title, tip}`), each map keyed by entity id, plus a display order per kind, authored by clients through the write-back lane. The block tree SHALL remain the only server-side conversation truth: a session's context is defined entirely by its tip block, and submitting a turn SHALL require nothing beyond the existing prompt submission whose parent is the tip.

#### Scenario: Session created in one browser appears in another
- **WHEN** one client creates a project and a session inside it
- **THEN** a second connected client's session tree shows the same project and session with identical fields

#### Scenario: A turn needs only the tip
- **WHEN** a client submits a prompt with a session's tip block as parent
- **THEN** the turn proceeds like any other, and the session fields play no part server-side beyond being synced text

### Requirement: Split forks a session at any block, forever
A client SHALL be able to create a session whose tip is any committed block id (a split). The new session's context is the walked chain from that block to root — physically shared with any session whose chain passes through the same block. No block SHALL be copied or created by a split. No operation SHALL merge or re-parent sessions: once split, forever split.

#### Scenario: Split shares history and diverges forward
- **WHEN** a session is split at a block, the original continues to a second response, and the fork turns from the split block
- **THEN** the original's later blocks are absent from the fork's context and vice versa, while everything up to the split block appears in both, and the store gained no blocks from the split itself

#### Scenario: Duplicate split mints no blocks
- **WHEN** a split is performed
- **THEN** the block store's contents are byte-identical before and after, apart from blocks any subsequent turn commits

### Requirement: Tip identifies the session's next turn parent
Each session's tip SHALL be either null (empty session: the next prompt commits as a root under that session) or an existing committed block id, validated for existence (never for meaning) when written. Clients move the tip when the turn's response commit arrives on the sync plane.

#### Scenario: Empty session tips null
- **WHEN** a session is created without a split point
- **THEN** its tip is null, and its first prompt commits as a root block

#### Scenario: Nonexistent tip refused at write
- **WHEN** a client authors a session entry whose tip names no committed block
- **THEN** the write is rejected by the server's schema gate and no peer observes the entry

### Requirement: Deleting a session or project tombstones the opinion only
Deletion of a session or project SHALL set a tombstone flag on the entity entry. Tombstoned entities SHALL render as deleted and SHALL NOT be offered for new turns. Every block the session ever touched SHALL remain readable, and the tombstone flag SHALL itself be an editable opinion (un-deleting is permitted; blocks are unaffected either way).

#### Scenario: Deleted session's blocks outlive it
- **WHEN** a session with committed history is deleted
- **THEN** its entity renders as tombstoned, while every block of its history is still served by the block read surfaces

### Requirement: Project paths are confined to declared roots
A project entry's path SHALL be an absolute path under one of the `projects.roots` declared in settings, checked component-wise by the server when the entry is written: no `.` or `..` components, and only exact or strict-descendant containment counts (a look-alike sibling prefix is outside the root). Each path SHALL name at most one live (untombstoned) project; the path SHALL NOT be required to exist. Entries failing any check SHALL be rejected and SHALL not reach any peer.

#### Scenario: Path outside the roots rejected
- **WHEN** a client authors a project whose path is outside every declared root
- **THEN** the write is rejected, peers never see it, and the rejecting client can detect the rejection

#### Scenario: Not-yet-existing path accepted
- **WHEN** a project's path lies under a declared root but does not exist on the server's filesystem
- **THEN** the write is accepted (the anchor is validated, not created)

#### Scenario: Prefix-lookalike sibling rejected
- **WHEN** the root is `/srv/work` and a project path is `/srv/workx`
- **THEN** the write is rejected: name-prefix resemblance is not path containment

#### Scenario: Traversal components rejected
- **WHEN** a project path contains `..` (e.g. `/srv/work/../etc`)
- **THEN** the write is rejected without any filesystem resolution

#### Scenario: Live path collision rejected
- **WHEN** a create, rename, or undelete points a live project at a folder another live project already claims (paths compared normalized, component-wise)
- **THEN** the write is rejected, so no folder ever names two projects (tombstoning releases the path)

### Requirement: The inspector makes the session model visible
The client page SHALL render the project/session tree in display order with tips marked, a split affordance on every displayed message, and per-block session badges — all derived from the synced document alone — plus a context preview of the selected tip sourced from the context-preview read surface (empty when the tip is null). All entity text SHALL render inertly, never as markup. The surface is disposable: the shell (change 7) replaces it.

#### Scenario: Badges track shared ancestry
- **WHEN** a session is split at block X and both sessions continue
- **THEN** blocks up to and including X carry both sessions' badges and each side's later blocks carry only their own

#### Scenario: Peer-authored markup renders as text
- **WHEN** a project or session name contains HTML markup
- **THEN** every client displays it verbatim as literal text
