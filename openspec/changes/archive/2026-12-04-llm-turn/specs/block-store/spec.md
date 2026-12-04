# block-store Specification (delta)

## Purpose

Activates the provenance slot of the immutable block log: an append may carry provenance text, and the store persists and returns it exactly, never interpreting it.

## MODIFIED Requirements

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

## ADDED Requirements

### Requirement: Provenance slot round-trips exact text
A provenance value supplied with an append SHALL be stored as exact text and returned unchanged under the same round-trip guarantee as the payload; the store SHALL NOT interpret, validate, or normalize its content, and an append without provenance SHALL read back as unset.

#### Scenario: Provenance text round-trips
- **WHEN** a block is appended with a provenance value and read back
- **THEN** the retrieved provenance is byte-identical to what was appended, whatever its JSON shape

#### Scenario: Append without provenance stays unset
- **WHEN** a block is appended with no provenance value
- **THEN** the block reads back with provenance unset
