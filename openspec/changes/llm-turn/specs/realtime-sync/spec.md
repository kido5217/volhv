# realtime-sync Specification (delta)

## Purpose

Exposes the block log's provenance through the HTTP read surface without interpreting it.

## ADDED Requirements

### Requirement: HTTP block reads carry committed provenance
The provenance the server commits SHALL be JSON text or unset. Block reads SHALL return each block's provenance as the stored text embedded verbatim under that covenant, and null for a block committed without provenance; SHALL NOT interpret, validate, or normalize it, nor alter any other field; and SHALL fail, not serve altered or escaped output, where a stored value violates the covenant.

#### Scenario: Stored envelope served verbatim
- **WHEN** a response block with a provenance value is read over HTTP (history or by-id)
- **THEN** its provenance field carries the stored text exactly, as the JSON value that was stored, not an escaped string

#### Scenario: Unset provenance reads null
- **WHEN** a prompt block, or a block committed without provenance, is read over HTTP
- **THEN** the provenance field is present and null, and every other field of the response is unchanged
