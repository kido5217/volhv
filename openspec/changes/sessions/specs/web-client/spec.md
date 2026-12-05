# Spec Delta

## ADDED Requirements

### Requirement: Context preview read surface
The server SHALL expose a read-only endpoint that, given a block id,
returns the exact assembled message list a turn parented at that block
would send to the provider — produced by the same assembly path real
turns use, without invoking the provider or committing anything. An
unknown block id SHALL yield the same not-found status the block reads
use. The response SHALL mark whether truncation applied and how many
blocks were dropped.

#### Scenario: Preview matches what a turn would send
- **WHEN** a context is previewed at a block and then a real turn is
  submitted with that block as parent
- **THEN** the provider request's messages equal the same assembler's
  output over the previewed list extended by the new prompt as a final
  user message (the preview is the pre-prompt form; the live +1 can
  shift truncation by one dropped ancestor)

#### Scenario: Preview commits nothing
- **WHEN** any number of previews are requested
- **THEN** the block store and document state are byte-unchanged

#### Scenario: Unknown parent is a 404
- **WHEN** a preview names a block id that was never committed
- **THEN** the endpoint answers with the same 404 semantics as block
  reads
