# Spec Delta

## MODIFIED Requirements

### Requirement: Provider call speaks the configured endpoint's chat-completions dialect
Each generation attempt SHALL be one self-contained HTTP completion
request to the configured endpoint URL, naming the configured model id,
carrying the turn's assembled message list in order as the request's
messages, and authenticated with the configured API key. The call SHALL
carry no conversation state that outlives it: request content SHALL
depend only on this turn's inputs (its assembled context) and the
resolved settings, never on provider-side stored context.

#### Scenario: Request carries settings and prompt
- **WHEN** a turn starts with a resolved endpoint url, model id, and key
- **THEN** the completion request targets that endpoint's
  chat-completions path, names that model, authenticates with that key,
  and its messages array is exactly the turn's assembled context —
  ending with this turn's prompt

#### Scenario: Calls are stateless
- **WHEN** a second turn follows a first on the same server
- **THEN** the second request may carry the first turn's committed
  blocks as context material, but it references no provider-side stored
  state, and replaying the same request against the endpoint depends on
  nothing the provider retained from earlier calls
