# Selected-content Sessions

The adapter advertises `{ "version": 1 }` under
`agentCapabilities._meta["io.github.euri10.louiselm.selectedContent"]`.
An editor may request an immutable contract in `session/new._meta` under the
same key, with positive integer limits:

```json
{"version":1,"input_bytes":131072,"output_bytes":65536,"max_tokens":4096,"timeout_ms":30000}
```

Input is capped at 131072 bytes, combined answer/thought output at 65536 bytes,
output tokens at 8192 and the local deadline at 30000 milliseconds. The closed
record refuses unknown fields, unsupported versions, MCP servers and additional
directories before MCP setup. The response acknowledges exact limits under
the same key. Sessions without the contract retain ordinary permission modes.

The contract is independent of mutable modes: even YOLO and Plan cannot grant
tools. The registry advertises no tools and refuses direct execution. Streaming
rejects every tool delta before accumulation or execution. One prompt attempt
and one Model request are permitted; failure, cancellation or timeout cannot
become a retry or tool-using follow-up. The single-send policy reaches the HTTP
sender: SSE reconnects, server `retry` directives, HTTP retries and redirects
cannot send another completion POST. An incomplete response fails even if it
already emitted text. Only text snapshots are accepted, with
complete input validated before admission; no source is read or truncated.
The token cap survives clearing or increasing the mutable option.

Streaming caps apply before chunks reach ACP. Limit/deadline refusal drops the
owned stream and cancels its token, with no extra task. Cancellation establishes
neither upstream billing nor refunds. No usage event means unknown usage.
Helpers persist neither raw history nor source-derived titles and cannot be
restored as ordinary persisted Sessions. Explicit protocol logging uses the
existing logging/redaction policy. When logging is enabled, `session/new._meta`
includes `logJsonlPath` alongside the acknowledged limits, and `session/list`
includes the same log path. Neither response advertises helper `historyJsonlPath`.

Editors own Provider disclosure authority, qualification, the whole-job/parent
allowance, answer/reference validation and adapter-process disposal. This is
tool confinement in the maintained harness, not kernel containment of arbitrary
Agent executables or certification of Model answer quality.

`cargo test --locked selected_content` covers actual registry/streaming denial,
creation refusal, input/answer/thought limits, immutable token caps,
single-attempt behavior, absent usage, persistence and deadlines with offline
fake Provider streams and the shipped `serve` binary against localhost HTTP
fixtures. `cargo test --test serve_stream_retries` also checks that ordinary
Sessions retain at most three retries before any completion event, never append
a replayed generation, and release pending responses on cancellation or drop.
The complete adapter gates remain required.

## Local bulk reads from a main Session

The Linux ACP v1 adapter advertises version 4 under
`agentCapabilities._meta["io.github.euri10.louiselm.bulkRead"]`. An editor
opts in separately on each `session/prompt` using the same metadata key.
Send this only for an explicitly matched, authorized workload. An absent
or older capability means ordinary reads. Worker `selectedContent` remains version 1.

```json
{"version":4,"turnId":"parent-admission","paths":["/project/ci.log"],"directories":["/project/reports","/project/docs"],"exclude":["/project/reports/private","/project/docs/agent-testing.md"],"minBytes":4096}
```

Supply all three arrays, using `[]` for unused lists. Select 1–64 exact files
and directory trees in total, a positive minimum byte count up to 131072 and
the parent turn ID (256 bytes). Use canonical absolute paths up to 512 bytes,
unique within each list, with no trailing slash, root, empty or dot components,
control characters or glob syntax. Standing permission includes edits and new
descendants. A new `reports/run.log` qualifies where `reports-old/run.log` does
not. No directory listing is sent.

The operator must exclude sensitive files and every required reference by
its real path. Up to 64 exclusions protect the exact name and its descendants
even against explicit allows. Here `docs/agent-testing.md` stays available
through ordinary reads. The editor must recheck the resolved path against
the admitted rule before sharing it with a worker.

The adapter adds optional `question` and `whole_file` fields to `read_file` for that
prompt. A successful local read must match an approved canonical path without
aliasing, have a nonblank question of at most 4096 bytes, and omit both
`line` and `limit`. AGENTS.md, CLAUDE.md, GEMINI.md and SKILL.md stay direct.
Editor-backed reads, shell and MCP tools stay direct. A question alone
qualifies only a complete read below 200 lines without character truncation.

For complete analysis of a 2,000-line report, use these tool arguments.

```json
{"path":"reports/run.log","question":"Which failures recur?","whole_file":true}
```

Only boolean `true` permits a larger snapshot. The adapter joins all LF or
CRLF lines with LF, omitting the final terminator. It refuses snapshots over
131072 bytes and never submits a prefix. The editor must also enforce the
configured limit on the complete encoded prompt, including instructions,
question, path, provenance and JSON overhead, before worker dispatch.

Before appending the result to history, the adapter requests
`_louiselm/bulkRead` with `sessionId`, `turnId`, `jobId`, resolved `path`, `question`,
boolean `wholeFile` and complete line-normalized `content`. The editor checks authority and
qualification, runs the confined helper and returns either a bounded
`answer` and nonempty `references` (inclusive 1-based `first` and `last`),
or a direct-read `reason`. The adapter supplies the path itself. A bad reply,
bridge error or 31-second transport timeout keeps the authorized read.
The extra second allows the editor to settle its 30-second job. Cancellation
ends the wait. Ordinary main history still persists the Model's tool arguments
and the actual result it consumed. Keep questions free of private context.

On Linux the adapter checks the actual confined file descriptor via
`/proc/self/fd` before and after reading. Unverifiable files, aliases and
multiple hard links stay direct. It pins the opened file while waiting and
repeats only the original confined local read, checking device, inode and
the complete normalized snapshot, including changes past line 200.
A changed result returns the current direct output with `source_changed`.
A changed path or lost access fails with `source_unavailable`. Incomplete
whole-file fallbacks start with
`[Incomplete read. Request targeted lines with line and limit.]` within
the ordinary 200-line and 65,536-character limits. A worker gets one
attempt. The editor must bypass duplicate failures for the same Session,
turn, extent, path, normalized contents and question. The ACP tool
update carries the disposition in `rawOutput.reader`. For each bridge request
the adapter generates a fresh 32-character lowercase hexadecimal UUID and
returns it as `rawOutput.readerJobId` even if the source disappears. Match
that ID to the request before applying a decision. It stays out of Model
messages. Direct decisions before the bridge have no job ID and use
`instruction`, `excluded`, `outside_scope`, `unverified_path`, `ordinary_read`,
`client_read` or `read_size`. A worker never supplies
a path to open. No fallback replays a parent turn or invokes another tool.
