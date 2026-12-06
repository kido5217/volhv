# llm-provider Specification

## Purpose

Defines how the server talks to a real LLM provider: the wire dialect it speaks, how streamed text arrives as ordered deltas, how completion metadata is reported, and the retry, stall, and key-presence rules that decide when a call succeeds or fails.

## Requirements

### Requirement: Provider call speaks the configured endpoint's chat-completions dialect
Each generation attempt SHALL be one self-contained HTTP completion request to the configured endpoint URL, naming the configured model id, carrying the turn's assembled message list in order as the request's messages, and authenticated with the configured API key. The call SHALL carry no conversation state that outlives it: request content SHALL depend only on this turn's inputs (its assembled context) and the resolved settings, never on provider-side stored context.

#### Scenario: Request carries settings and prompt
- **WHEN** a turn starts with a resolved endpoint url, model id, and key
- **THEN** the completion request targets that endpoint's chat-completions path, names that model, authenticates with that key, and its messages array is exactly the turn's assembled context — ending with this turn's prompt

#### Scenario: Calls are stateless
- **WHEN** a second turn follows a first on the same server
- **THEN** the second request may carry the first turn's committed blocks as context material, but it references no provider-side stored state, and replaying the same request against the endpoint depends on nothing the provider retained from earlier calls

### Requirement: Streamed text arrives as ordered deltas
While a provider response streams, the provider layer SHALL surface each text delta exactly once, in arrival order, and SHALL surface nothing after the stream's terminal event or failure.

#### Scenario: Deltas reassemble the response
- **WHEN** a provider response streams several text chunks
- **THEN** the consumer observes deltas in order whose concatenation equals the full response text

#### Scenario: Metadata-only final chunk yields no text
- **WHEN** the provider's final chunk carries usage metadata and no text content
- **THEN** no empty or spurious text delta is surfaced for it

### Requirement: Completion reports usage and finish reason as provided
At normal stream completion the provider layer SHALL report a completion carrying the token usage the provider reported (input and output counts) and its finish reason. A field the provider did not report SHALL be reported as absent, never guessed or defaulted.

#### Scenario: Reported usage is carried
- **WHEN** a streamed response ends with a usage report
- **THEN** the completion carries those input and output token counts

#### Scenario: Silent server yields absent usage
- **WHEN** a streamed response ends without ever sending usage
- **THEN** the completion reports usage absent and is otherwise a normal completion

#### Scenario: Truncation by length is a completion, not a failure
- **WHEN** a response ends with a finish reason indicating the output hit a length limit
- **THEN** the completion reports that finish reason and the turn is treated as successful

### Requirement: A stream ending without completion is a failure
If the provider response ends without a completion signal — transport drop, an error reported on the stream, or a close that never delivered the terminal sentinel — the provider layer SHALL report failure, never a completion for the partial text. A terminal close that carried the sentinel without reporting a finish reason is a completion whose finish reason is simply absent.

#### Scenario: Mid-stream drop fails
- **WHEN** deltas were delivered and then the connection drops without a finish
- **THEN** the provider layer reports failure and no completion event reaches the consumer

#### Scenario: Stream error event fails
- **WHEN** the provider reports an error within the response stream
- **THEN** the provider layer reports failure

### Requirement: Pre-stream retry with bounded backoff
Before any text delta of a turn has been surfaced, a failed attempt SHALL be retried at most three times for a connection that cannot be established (refused, or not established within the connect budget), or for rate-limit, timeout, and server-error responses, honoring a server-provided retry delay when present but never waiting beyond a fixed ceiling, and SHALL NOT be retried for client-error responses other than rate-limit and timeout (429/408). Exhausting the attempts SHALL report failure.

#### Scenario: Excessive retry delay is capped
- **WHEN** a rate-limit response asks for a retry delay far beyond the ceiling
- **THEN** the retry waits no longer than the ceiling

#### Scenario: Rate-limit response is retried after its delay
- **WHEN** an attempt is rejected with a rate-limit status carrying a retry delay
- **THEN** the request is repeated no sooner than that delay and, if the retry succeeds, the turn proceeds

#### Scenario: Non-seconds retry delay counts as absent
- **WHEN** the rate-limit response carries a retry delay that is not a plain number of seconds
- **THEN** the retry waits on the ordinary bounded backoff instead

#### Scenario: Unreachable endpoint retries then fails
- **WHEN** the endpoint cannot be connected to — refused, or not established within the connect budget — on every allowed attempt
- **THEN** the request is retried within the bounded count and the turn then reports failure

#### Scenario: Authentication rejection is not retried
- **WHEN** an attempt is rejected with a client-error status such as unauthorized
- **THEN** no further request is made and the turn reports failure

### Requirement: Stalled streams fail within bounded time
The provider layer SHALL bound how long it waits for the first text delta of an attempt and, once that attempt is streaming, how long it tolerates silence between stream events — any parsed event, including a provider keepalive, resets the idle clock; the first-delta budget is not charged for time spent waiting between attempts. Breaching either budget SHALL report failure. A stream that has already surfaced a delta SHALL never be re-requested.

#### Scenario: First-delta budget breach fails the turn
- **WHEN** a connected response produces no text delta within the first-delta budget
- **THEN** the provider layer reports failure and issues no further request

#### Scenario: Mid-stream silence fails without re-request
- **WHEN** deltas arrive and then the stream falls silent beyond the idle budget
- **THEN** the provider layer reports failure and the endpoint has received exactly one request for that turn

### Requirement: An unconfigured key prevents provider calls
While no LLM API key is configured, the provider layer SHALL issue no completion request and SHALL report a key-missing failure naming the settings key — never a key value.

#### Scenario: No key, no request
- **WHEN** a provider call is attempted with no key configured
- **THEN** no HTTP request is issued and the failure names the missing key
