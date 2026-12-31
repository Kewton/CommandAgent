# output-limit-feedback

Synthetic corpus for Issue #958: the reasoning count of an OpenAI-compatible
Chat Completions response, and one fixed recovery sentence after a reply that
hit the output limit (`--num-predict`).

This is not a model capability or bench measurement. It contains no task
text, expected answers, generated code, relay records, or run records from
any bench or smoke run, and it says nothing about how a model answers the
sentence.

## Origin

Every row in `fixtures/events.jsonl` is a scripted run written for this case.
`tests/output_limit_feedback.rs` serves the row's `script` as Chat Completions
bodies from a loopback stand-in on `127.0.0.1` (one body per request, no
credentials) to the real `openai-compatible` client, so every turn goes
through the parser, the client, `provider_call`, and the minimal loop. The
bodies hold short reply texts, empty replies, `Write` of `notes.md`, `Read`
of a seeded `seed.md`, an XML fallback `Write`, and malformed tool calls:
arguments cut off inside a string, another syntax error, a missing
`function.name` or `function.arguments`, and arguments that are not an
object. A step's `completion` is the reported `usage.completion_tokens`, its
`reasoning` the raw `usage.completion_tokens_details.reasoning_tokens` value
(valid, zero, negative, fractional, a string, or above the completion
total), and `fails` marks a body that does not parse. No model, key, or
external provider is used.

Each row's `base` was recorded from the base commit
`c84aaa8203b533c7945068f4c7a8fc09bfea2be3`, before this change, by checking
out `src/` at that commit, running the same test, and restoring `src/`:

- `outcome`: the stop reason and iteration count, or the error text;
- `calls`: the number of requests the stand-in received;
- `request_digests`: SHA-256 (first 8 bytes) of each request body, with the
  temporary root and the stand-in address normalized;
- `event_names`: the event-name sequence;
- `event_digest`: one digest of every event in order, with the numbers of
  keys ending in `_ms`, `estimated_prompt_tokens_sent`, and
  `estimated_stable_prefix_chars` replaced, and, inside strings, the root,
  the address, generated ids (UUIDs), `elapsed_ms: N`, and
  `total_duration_ms=N` normalized. Every other key and value is compared as
  written.

Every body reports `prompt_tokens` above any request size estimate, so the
process-wide context-truncation warning never fires and no row depends on
the tests that ran before it. No row depends on wall-clock time or on the
platform, so macOS and Linux produce the same digests.

With the change, the test takes the sentence back out of each request that
carries it (from the end of the last message, or the whole message when it
was the sentence alone), and removes the new event and the newly reported
`provider_reasoning_tokens` from the events; the result must equal `base`
exactly. So the call count, the outcome, the existing feedback of every
request, and every existing event stay as they were. The `expect` entries
are written from the Issue's rules, not from the new implementation's
output.

## Issue #1658

The `base` of the rows below was re-recorded from this change, because the new
rule changes what these scripted runs do. Every other row is still the
recording of `c84aaa82`. `source` stays, as it names the origin of the script.

| Row | What differs from the earlier recording | Reason |
|---|---|---|
| `accepted-final-at-limit` | a second request and reply; the script gained that final reply | a cut-off reply is never a completion |
| `no-tool-missing-artifact` | no `artifact_stagnation_feedback`; request 1 | a cut-off reply is handled before the missing-path check, and the sentence names the path |
| `reasoning-other-turn`, `reasoning-malformed-values` | the same, at the request after the cut-off reply | the same |
| `guard-default-stop` | the same; also the stop text and the session count and limit of `loop_stop` | the same, and the count is since the last work, with a fixed total for the session |
| `empty-stage-rewrite` | no empty-response events; request 1 | a cut-off reply without text counts only as cut off |
| `fresh-session-retry` | two `empty_response_escalation` events fewer; request 3 also holds the second empty-response nudge | the third empty reply is cut off, so it no longer raises the empty count; the feedback the cut-off request carried is sent again |
| `reasoning-malformed-values` | also request 4, which holds the stalled-creation feedback again | the feedback the cut-off request carried is sent again |

The values of `c84aaa82`, before they were recorded again, for every field of
`base` that differs:

- `no-tool-missing-artifact`
  - `event_digest`: `6d679df5dde0c8d4`
  - `event_names` also had: `artifact_stagnation_feedback`
  - `request_digests`: `46cb73cf8d9e2bc3`, `5d267f5d9227ae98`, `e5ba916c1349dfcf`
- `empty-stage-rewrite`
  - `event_digest`: `10005cb0676302c8`
  - `event_names` also had: `empty_response_escalation`, `empty_response_recovered`
  - `request_digests`: `46cb73cf8d9e2bc3`, `e46cf3fdef82ff43`, `e5ba916c1349dfcf`
- `fresh-session-retry`
  - `event_digest`: `0f40e5b2db3ee7a1`
  - `event_names` also had: `empty_response_escalation`, `empty_response_escalation`
- `guard-default-stop`
  - `event_digest`: `d52dd65d40bc1f9a`
  - `event_names` also had: `artifact_stagnation_feedback`
  - `outcome`: `{"error":"max_length_no_tool_call_repeated: 2 output-limit responses without tool calls since the last successful Write/Edit (limit=2, total_duration_ms=<N>)\nPaths:\n- recovery prompt saved: .commandagent/repairs/repair-max_length_no_tool_call_repeated-<ID>.md\n- recovery YAML saved: .commandagent/plans/recovery-ultra-plan-max_length_no_tool_call_repeated-<ID>.yaml\nCommands:\n- suggested command: /ultra-plan-run --profile generic \"$(cat .commandagent/repairs/repair-max_length_no_tool_call_repeated-<ID>.md)\"\n- suggested YAML command: /run-ultra-plan .commandagent/plans/recovery-ultra-plan-max_length_no_tool_call_repeated-<ID>.yaml"}`
  - `request_digests`: `46cb73cf8d9e2bc3`, `5d267f5d9227ae98`
- `accepted-final-at-limit`
  - `calls`: `1`
  - `event_digest`: `400bda1cb04ce71f`
  - `event_names`: `step_obligation_scope`, `provider_request`, `provider_response`, `provider_turn_duration`
  - `outcome`: `{"iterations":1,"stop_reason":"AssistantFinal"}`
  - `request_digests`: `5862c6c566dc6f39`
  - `script`: `[{"content":"A notes file keeps short notes.","completion":100,"reasoning":70}]`
  - `expect`: `{"feedback":[]}`
- `reasoning-malformed-values`
  - `event_digest`: `85826e9f4d72958a`
  - `event_names` also had: `artifact_stagnation_feedback`
  - `request_digests`: `46cb73cf8d9e2bc3`, `3b37c7f8f09c2935`, `4962152ecc72f319`, `78642c634f8d12d4`, `bac89bf3490f0c58`, `be41e630a1892230`
- `reasoning-other-turn`
  - `event_digest`: `2ca207f35686cc46`
  - `event_names` also had: `artifact_stagnation_feedback`
  - `request_digests`: `46cb73cf8d9e2bc3`, `3b37c7f8f09c2935`, `edb80c20f9a2248b`, `f6f3e3f46bce44ca`

Two rows were recorded once more, when the feedback that was waiting came to
be sent again after a cut-off reply: the request after that reply now holds the
feedback of the cut-off request before the sentence. In `fresh-session-retry`
that is the second empty-response nudge, in `reasoning-malformed-values` the
stalled-creation feedback for `notes.md`. The
`caller_scope` of that turn went from `executor` to `repair`, which is the
reason for the new `event_digest`. The values before this were:

- `fresh-session-retry`: `request_digests[3]` `46cb73cf8d9e2bc3`,
  `event_digest` `2ac77deb82d1ca72`
- `reasoning-malformed-values`: `request_digests[4]` `ad755757242d68de`,
  `event_digest` `2a6bb8cebc6174ed`

The test also removes the additive `reply_cut_off` field of a cut-off reply and
the two session fields of `loop_stop` before comparing. The scenarios of the
new rule are inline in the test, not rows here: they have no base.

Cases that need crate-internal options (a configured max-length guard
limit, a client without XML fallback, the last iteration) run in the leaf
tests in `src/minimal_loop/loop_run/output_limit_feedback/tests.rs`.

## Reasoning count

`usage.completion_tokens_details.reasoning_tokens` becomes
`ProviderResponseMetadata.reasoning_tokens` under the #928 rule: an unsigned
integer that fits in `u64` is kept, an explicit `0` stays `0`, and a missing,
null, negative, fractional, string, or out-of-range value, or one above the
reported completion total, is unreported. `provider_turn_duration` carries
`provider_reasoning_tokens` only when the value was kept. A body that fails
to parse has no metadata, so the reasoning share of a run is measured only
over the responses that parsed; a parse-error turn is missing, never zero.

## Event contract

`output_limit_feedback` is written once for each request that carried the
sentence and reached the client:

| Field | Meaning |
|---|---|
| `kind` | `no_tool_call_at_output_limit` or `tool_arguments_truncated_at_output_limit` |
| `attempt` | requests of that kind sent so far in the run |
| `num_predict` | the configured output limit |
| `completion_tokens` | the reported completion count of the cut-off turn; absent when the provider reported none |
| `prompt_version` | `3` |
| `provider_reasoning_tokens` | only when that same turn reported a kept value |

It holds no prompt, model text, tool arguments, or path.

- `no_tool_call_at_output_limit`: a cut-off reply without tool calls: the
  provider marked it as cut off, or `completion_tokens >= num_predict` with
  `num_predict > 0` (Issue #1658). The sentence names `num_predict` only in
  the second case.
- `tool_arguments_truncated_at_output_limit`: a native tool-call parse error
  after which the loop sends another request (a native retry, or the switch
  to XML fallback once the native retries are spent), whose typed context
  says the arguments ended early and whose reported completion count is at
  least `num_predict > 0`. Another syntax error, a missing name or
  arguments, non-object arguments, or a count below the limit keep only the
  existing malformed-call feedback (row `truncated-below-limit-xml-fallback`
  is the control for the XML fallback request).

No sentence and no event follow a reply after which no request is sent: the
last iteration, a max-length guard stop, an exhausted malformed retry that
ends the run without XML fallback, or an accepted final. A reply with a tool
call never gets the sentence.

## Dispatch and late workers

The request that carries the sentence and the run share one dispatch state
per provider call that moves once: the provider call's worker dispatches it
right before it asks the client, or the run closes it once the call
returned. A request dispatched and then cancelled or timed out still writes
its event, and the sentence is not armed again. A call that returned first
writes nothing and arms the sentence again for the next request, which then
carries it once and writes the event as attempt 1; a worker that reaches the
client after the call already returned (cancelled or timed out) does not
send that request and returns the interruption error instead (leaf tests
hold the worker at that point with a test-only gate). That is the only
cancel and timeout behavior that changes, and only for the request that
carries the sentence. Every other request is forwarded as before, a late
worker included, with the same provider-call result (leaf test against the
bare client, for both a cancel and a timeout).

## A request that carries both notices (Issue #965)

When a `COMMANDAGENT_BUDGET_CLOSING=once` run puts the Issue #957 notice and
this sentence in the same single request, the two leaves share that
request's one dispatch state. The #958 watch, nearest the client, takes the
one decision; the #957 entry and this leaf read the same answer after the
call returned. So the #957 `budget_closing` notice event and this event are
written exactly when that request reached the client. A call that returns
on a cancel or a timeout before the #958 watch decides sends nothing and
records neither: the #957
notice is not recorded (its guard never applies and it is not composed
again, as for a #957 notice request cancelled before dispatch), and this
sentence is armed again for the next request (leaf tests hold the worker
at that point, for both a cancel and a timeout). A run with the setting
off, a run with only the #957 notice, and a run with only this sentence
behave as before.

`tests/output_limit_feedback.rs` also runs one script with Issue #957's
`COMMANDAGENT_BUDGET_CLOSING=once` (not a fixture row, since every row's
base runs without it): the request that leaves three calls follows the
reply at the limit, and carries the #957 notice and the sentence in that
order, each once, with one event from each.

## Issue #1661

The Bash tool description now ends with the time limit of a command, so
the `request_digests` of every row were recorded again. Nothing else in `fixtures/events.jsonl`
changed. The sha256 of the file before this was
`5b2a8eccc4ef43d5616d540b8ce1872a0ee92b55aa295e5679a32e06c94e1d5a`.
