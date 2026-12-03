# realtime-sync Specification (delta)

## Purpose

Exposes the block log's provenance through the HTTP read surface without interpreting it.

## ADDED Requirements

### Requirement: HTTP block reads carry committed provenance
The provenance the server commits SHALL always be JSON text or unset. The server's block read surface SHALL return every block's stored provenance as the exact stored text embedded under that covenant, and SHALL return null for a block committed without provenance. Reading SHALL NOT interpret, validate, or normalize the provenance value, and SHALL NOT alter any other response field. A stored provenance value that violates the JSON covenant SHALL fail the read rather than be served altered or escaped.

#### Scenario: Stored envelope served verbatim
- **WHEN** a response block with a provenance value is read over HTTP (history or by-id)
- **THEN** its provenance field carries the stored text exactly, as the JSON value that was stored, not an escaped string

#### Scenario: Unset provenance reads null
- **WHEN** a prompt block, or a block committed without provenance, is read over HTTP
- **THEN** the provenance field is present and null, and every other field of the response is unchanged
