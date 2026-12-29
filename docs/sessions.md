# Sessions and modes

## Supported Modes

Ordinary sessions receive a concise adapter-owned coding instruction with the
current mode's permission rules on every provider request. It is assembled with
the advertised tools and conversation, never stored or replayed as conversation
history. Plan adds its read-only restrictions. Selected-content sessions retain
their separate tool-less contract and do not receive this coding instruction.

Completed assistant reasoning is retained separately from visible answers in
ordinary session history. DeepSeek requests replay it as `reasoning_content`,
including after tool calls, subsequent prompts and load/resume, as required by
the provider's [thinking-mode contract](https://api-docs.deepseek.com/guides/thinking_mode/#tool-calls).
It counts toward the request-size budget and stays with its assistant/tool unit
when old history is dropped. Other providers' outgoing message formats are
unchanged; selected-content sessions still do not persist their payloads.

History filtering reserves the system instruction and the latest user prompt
within the estimated 256 KiB message budget before considering older messages
and complete assistant/tool units, including their argument strings. A current
prompt that cannot fit is rejected with `current prompt exceeds request size limit`
before provider work or history changes; its text is never silently dropped or
truncated. A subsequent smaller prompt can proceed normally.

After tools run, the next request must include the latest batch of calls and
results. If that batch cannot fit with the instruction and prompt, the adapter
saves it and stops the turn before sending another request. **The tools may
already have made changes.** Check their results before asking again. On a
new prompt, older batches can be omitted from the request as usual.

- `ask`
- `accept-edits`
- `plan`
- `yolo`

`session/set_mode` switches posture live during a session. In `accept-edits`, edit actions auto-approve while shell actions still prompt. In `yolo`, mutating tools auto-approve.

The current mode governs each subsequent provider request and tool dispatch.
Switching to Plan also prevents pending approvals and file preflight reads from
authorizing a later mutation; an operation already started is not undone.

In Plan mode the model can update the visible plan with `update_plan`. To leave
Plan, it can call `exit_plan_mode`, which requests your approval to switch to
`accept-edits`. Rejecting keeps the session in Plan mode. No later tool call in
the same provider response runs, even if the exit is approved. Mode updates are
reported to the editor if the turn is cancelled after the change.

Ordinary session mode, model, reasoning effort and output-token settings are
persisted before an update succeeds, including changes made between prompts.
Load and resume retain those settings without requiring another prompt first.
A failed save reports a storage error and leaves the previous settings intact.
Selected-content helpers remain ephemeral and retain their immutable limits.

If the session changes while load or resume connects to MCP servers, the
adapter stops waiting for setup and rejects the stale restore before replay.
This can happen when you send a prompt, change settings, clear history,
close or delete the session, or start a second restore. Retry only if the
session still exists.

Both ACP v1 load/resume and v2 resume take MCP servers and additional directory
roots from the current request. Omitted servers and roots are not restored from
the previous session. MCP connection settings, including credentials, are not
saved in session metadata; legacy settings are removed when a session is loaded.
On Unix, new state directories and session, history, and log files are private
to the owner; loaded session directories, metadata, and history are also restricted.

## Replaying tools

The adapter stores a success flag for replay and sends the result text to
the provider. ACP v1 load and v2 replay preserve `completed` for successful
tools and `failed` for unsuccessful or cancelled tools. A reused tool-call ID
is resolved within its own assistant turn, not against an earlier result.

Only a provider response that finishes with `tool_calls` can start tools.
If the provider hits its token limit or refuses a response, the adapter
keeps any visible answer and discards the unfinished calls. You can reload
the session and continue.

Tool history without a recorded outcome cannot be replayed. Loading it for
replay returns an error before restoring the session or emitting transcript
updates; start a new session instead. Text-only history and silent resume
without replay are unaffected. Outcomes are never guessed from result text.

## Clearing history

In ordinary sessions, sending `/clear` as the only text block clears both the
in-memory conversation and persisted replay history without calling a provider
or tool. Session settings, permission decisions, title, and cumulative spend are
retained. Clearing an active turn is rejected; a failed disk update leaves the
history intact. In selected-content helpers, `/clear` is literal input and does
not reset their one-attempt limit.
