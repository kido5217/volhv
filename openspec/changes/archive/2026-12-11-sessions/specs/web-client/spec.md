# Spec Delta

## ADDED Requirements

### Requirement: Context preview read surface
The server SHALL expose a read-only endpoint that, given a block id,
returns the assembled ancestor message list produced by the same
assembly path real turns use, without invoking the provider or
committing anything. The message list SHALL be the pre-prompt,
pre-truncation-marker form, and the response SHALL carry the structured
dropped count alongside it. An unknown block id SHALL yield the same
not-found status the block reads use.

#### Scenario: Preview matches what a turn would send
- **WHEN** a context is previewed at a block and then a real turn is
  submitted with that block as parent
- **THEN** the provider request's ancestor messages equal the same
  assembler's output over the previewed list extended by the new prompt
  as a final user message, plus the truncation marker whenever the live
  dropped count is non-null (the +1 can push one more ancestor over the
  cap; the marker never counts against it)

#### Scenario: Preview commits nothing
- **WHEN** any number of previews are requested
- **THEN** the block store and document state are byte-unchanged

#### Scenario: Unknown parent is a 404
- **WHEN** a preview names a block id that was never committed
- **THEN** the endpoint answers with the same 404 semantics as block
  reads
