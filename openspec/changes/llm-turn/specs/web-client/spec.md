# web-client Specification (delta)

## Purpose

Widens the committed-block read surface to also serve each block's stored provenance, without interpreting it.

## MODIFIED Requirements

### Requirement: Committed block content comes from a server read surface
The server SHALL expose committed block content for plain HTTP read from its own origin — the full list in stable append order, and lookup by block id — returning each block's exact stored payload text. Block content SHALL NOT be transported inside the document sync stream.

#### Scenario: Fresh load retrieves content
- **WHEN** a page loads against a store with committed blocks
- **THEN** it retrieves every committed block's id, parent, kind, and payload text from the read surface, in order

#### Scenario: Commit retrieves its block
- **WHEN** a replica observes a turn's commit on the sync stream
- **THEN** it fetches that block by id from the read surface and the payload text equals the final streamed text

#### Scenario: Unknown block id
- **WHEN** a read request names a block id the store does not have
- **THEN** the response is a not-found error

## ADDED Requirements

### Requirement: Block reads carry committed provenance
The provenance the server commits SHALL be JSON text or unset. Block reads SHALL return each block's provenance as the stored text embedded verbatim under that covenant, and null for a block committed without provenance; SHALL NOT interpret, validate, or normalize it, nor alter any other field; and SHALL fail, not serve altered or escaped output, where a stored value violates the covenant.

#### Scenario: Stored envelope served verbatim
- **WHEN** a response block with a provenance value is read over HTTP (history or by-id)
- **THEN** its provenance field carries the stored text exactly, as the JSON value that was stored, not an escaped string

#### Scenario: Unset provenance reads null
- **WHEN** a prompt block, or a block committed without provenance, is read over HTTP
- **THEN** the provenance field is present and null, and every other field of the response is unchanged
