<p align="center">
  <img src="docs/assets/banner.png" alt="inspect-jsonl: inspect Claude and Codex JSONL session logs" width="880">
</p>

<p align="center"><strong>Inspect Claude and Codex JSONL session logs from the command line</strong></p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/github/license/conao3/rust-inspect-jsonl" alt="License: Apache-2.0"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-edition%202024-orange" alt="Rust edition 2024"></a>
  <a href="https://github.com/conao3/rust-inspect-jsonl/stargazers"><img src="https://img.shields.io/github/stars/conao3/rust-inspect-jsonl?style=flat" alt="GitHub stars"></a>
</p>

<p align="center">
  <a href="#install-and-develop">Install</a> |
  <a href="#grammar">Grammar</a> |
  <a href="#streaming-exception">Streaming</a> |
  <a href="#commands">Commands</a> |
  <a href="#verification">Verification</a>
</p>

# inspect-jsonl

Raw Claude Code and OpenAI Codex JSONL session logs bury timestamps, token usage, and payload sizes inside dialect-specific wrappers (`message.content`, `payload`, `token_count.info.last_token_usage`), omit tool names on result records (`tool_result`, `function_call_output`), and mix thinking signatures or encrypted blobs into raw byte counts.

Run one command to stream a normalized NDJSON record per event plus a final parse summary:

```sh
rust-inspect-jsonl session inspect-session --session-log file://session.jsonl
```

Before (`session.jsonl`):

```json
{"type":"assistant","timestamp":"2026-02-27T09:36:33Z","message":{"usage":{"input_tokens":120,"output_tokens":45},"content":[{"type":"thinking","thinking":"Inspect lib.rs","signature":"sig_demo"},{"type":"tool_use","id":"toolu_01","name":"Read","input":{"file_path":"src/lib.rs"}}]}}
{"type":"user","timestamp":"2026-02-27T09:36:34Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_01","content":"pub mod session;\n"}]}}
```

After (stdout):

```json
{"Record":"event","LineNumber":1,"Timestamp":"2026-02-27T09:36:33Z","Dialect":"claude","EventType":"assistant","ToolName":"Read","ToolNames":["Read"],"Usage":{"input_tokens":120,"output_tokens":45},"Payload":{"Kind":"thinking","Kinds":["thinking","tool_use"],"Chars":40}}
{"Record":"event","LineNumber":2,"Timestamp":"2026-02-27T09:36:34Z","Dialect":"claude","EventType":"user","ToolName":"Read","ToolNames":["Read"],"Usage":{},"Payload":{"Kind":"tool_result","Kinds":["tool_result"],"Chars":17}}
{"Record":"summary","SchemaVersion":1,"ParsedLines":2,"SkippedCount":0,"SkippedLines":[]}
```

## Install and develop

Run directly with Nix:

```sh
nix run github:conao3/rust-inspect-jsonl -- session inspect-session --session-log file://session.jsonl
```

Or install from crates.io with Cargo:

```sh
cargo install rust-inspect-jsonl
```

Each [GitHub Release](https://github.com/conao3/rust-inspect-jsonl/releases) also carries prebuilt archives with SHA-256 checksums for `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, and `aarch64-apple-darwin`.

The repository ships a Nix flake with the package, checks, formatter, and Rust development shell:

```sh
nix develop
cargo run -- session inspect-session --session-log file://session.jsonl
```

## Grammar

The CLI uses an AWS CLI-style grammar: `rust-inspect-jsonl [global options] <command> <subcommand> [--parameter value ...]`.

- Parameters are named `--kebab-case` options. The CLI takes no positional arguments. Every boolean flag has a `--no-` form (`--strict` / `--no-strict`), and the last of the two wins.
- `file://` is a literal prefix stripped from known non-enum option values (no percent-decoding and no `~` expansion; non-streamed parameter files are capped at 16 MiB). For `--session-log` and `--session-logs`, `file://<path>` streams the file line by line, `-` reads stdin (`file:///dev/stdin` also works), and any other value is parsed as literal JSONL (with a `did you mean file://...` hint if a bare existing path fails as non-JSONL).
- Global options: `--output json|text|table` (default `json`), `--debug` / `--no-debug` (also reports each skipped line on stderr), `--version`.
- Trailing `help` works at every hierarchy level: `rust-inspect-jsonl help`, `rust-inspect-jsonl session help`, `rust-inspect-jsonl session inspect-session help`.

Exit codes:

| Code | Meaning |
|------|---------|
| `0` | Success, including clean early exit when downstream closes stdout (`BrokenPipe`) |
| `252` | CLI syntax or parameter error, including a `file://` path that cannot be opened or is a directory |
| `254` | Mid-stream log read error, a log with non-empty lines of which none is a JSON object, or any skipped line under `--strict` |
| `255` | Output write failure (other than `BrokenPipe`) or unexpected internal error |

### Streaming exception

Every `session` command writes a sequence of records instead of buffering one JSON document until EOF. `Record` names the type of each record, and the output ends with one `summary` record per log.

- `--output json` writes NDJSON: one compact JSON object per record, flushed per record when reading stdin or writing to a terminal.
- `--output text` writes one tab-separated line per record. The columns are the record's fields in JSON order, with the fields of `Payload` in place of `Payload`, so a record type always has the same number of columns. Lists are joined with `,`, objects are written as `key=value` pairs, deeper values are compact JSON, and missing or empty values are `None`.
- `--output table` draws a box per record, titled with the command name or `Summary`, and omits empty nested objects such as `Usage`.
- `text` and `table` escape ASCII/C1 control characters, Unicode bidirectional controls (`U+061C`, `U+200E`, `U+200F`, `U+202A..U+202E`, `U+2066..U+2069`), line/paragraph separators (`U+2028`, `U+2029`), and `U+FEFF`.
- If every non-empty line is invalid, the CLI writes its records before exiting with code `254`. An empty, ASCII-whitespace-only, or UTF-8-BOM-only log succeeds with `ParsedLines: 0`.

Logs are read one line at a time, including a final line without a newline. Parsed events are not accumulated, and the state kept across lines is limited:

| State | Limit |
|-------|-------|
| Line buffer | `--max-line-bytes` (default 64 MiB); a longer line is discarded as it is read and reported as skipped. The buffer shrinks back to 64 KiB after large lines |
| `SkippedLines` | First 1000 entries; `SkippedCount` always counts all of them |
| Tool calls awaiting a result | 16384 most recent per dialect |
| Completed tool calls, kept to name repeated results | 1024 most recently used per dialect |

A tool call whose ID or name exceeds 1024 bytes is reported but not paired with its result.

## Commands

Every command accepts these parameters:

- `--session-log`: JSONL session log (`file://<path>`, `-` or `file:///dev/stdin` for stdin, or literal JSONL text). `merge-sessions` takes `--session-logs` instead.
- `--max-line-bytes`: longest accepted line in bytes, excluding its newline (default `67108864`).
- `--strict` / `--no-strict`: exit with `254` after the normal output when any line was skipped.
- `--redact` / `--no-redact`: make the output safer to share. Tool names become `tool-1`, `tool-2`, and so on, consistently within one run; string values inside `Usage` become `[REDACTED]`; and `Source` becomes `source-1`, `source-2`, and so on. Timestamps, event types, payload kinds, `Usage` keys, numbers, and messages on stderr are not changed.

Every command ends with this record for each log:

```json
{"Record":"summary","SchemaVersion":1,"ParsedLines":2,"SkippedCount":0,"SkippedLines":[]}
```

`SchemaVersion` identifies the record schema. It is independent of the crate version and increases when a field is removed or changes meaning.

### `session inspect-session`

Streams one normalized `event` record per JSON object.

```sh
rust-inspect-jsonl session inspect-session --session-log file://session.jsonl
cat session.jsonl | rust-inspect-jsonl session inspect-session --session-log -
```

- `--summary-only` / `--no-summary-only`: omit event records and print only the final summary with identical counts, diagnostics, and exit status. This also skips tool-call tracking.

Normalization rules:

- **Input framing**: strips a leading UTF-8 BOM (`U+FEFF`) on line 1, reports UTF-16 LE/BE BOMs explicitly in `SkippedLines`, treats ASCII-whitespace-only lines as blank, and recovers after invalid UTF-8, malformed JSON, overlong lines, and JSON values that are not objects.
- **`Dialect`**: `codex` for records with a `payload` object or a Codex tool type, `claude` for records with a `message` object, a `sessionId`, or type `user` or `assistant`, and `unknown` otherwise.
- **`Timestamp`**: the first string or number among `timestamp`, `created_at`, and `createdAt`, passed through unchanged.
- **`EventType`**: the outer record type, so Codex tool and message records stay `response_item`; `Payload.Kind` tells them apart.
- **Parallel tools**: `ToolNames` lists every resolved tool name of the record in order, and `Payload.Kinds` lists the type of every typed content item. `ToolName` and `Payload.Kind` are their first entries.
- **`ToolName` resolution**: pairs Claude tool calls (`tool_use`, `server_tool_use`, `mcp_tool_use`) with tool results (`tool_result`, `mcp_tool_result`, `*_tool_result`) via `id` / `tool_use_id`, and pairs recognized Codex tool calls (`function_call`, `custom_tool_call`, `local_shell_call`, `web_search_call`, `mcp_tool_call`) with their `*_output` counterparts via `call_id` (falling back to `id`). Built-in Codex calls without an explicit `name` resolve to `"local_shell"` or `"web_search"`. Repeated results with the same ID resolve to the same name.
- **`Usage` invariant**: in event records, always an unaggregated JSON object (`{}` when absent or `null`). If an outer `"usage"` field is `null`, lookup falls back to `message.usage`, `payload.usage`, or Codex `token_count` `payload.info.last_token_usage` (never cumulative `total_token_usage`).
- **`Payload.Chars` sizing**: counts Unicode scalar values (`char` count, not UTF-8 byte length):
  - `text`, `input_text`, `output_text`, `summary_text`, `reasoning_text`: scalar count of the `text` string.
  - Claude `thinking`: scalar count of `thinking` only (`signature` is excluded); `redacted_thinking` counts as `0`.
  - Claude `tool_use` (and `server_tool_use` / `mcp_tool_use`): full serialized JSON scalar count of `input` (or string scalar count when `input` is a string), without unwrapping inner `text`, `content`, or `input` keys inside tool arguments.
  - Claude `tool_result`: sum of content blocks when `content` is an array, or direct scalar count of `content`.
  - Codex tool records: measures `arguments` (`function_call`, `mcp_tool_call`), `input` (`custom_tool_call`), `action` (`local_shell_call`, `web_search_call`), or `output` (`*_output`) rather than the outer wrapper.
  - Codex `reasoning`: measures non-empty `content`, falling back to `summary` items (`encrypted_content` is excluded).
  - Fallback objects and primitives: compact JSON serialized scalar count.

Keep only the event lines:

```sh
rust-inspect-jsonl session inspect-session --session-log file://session.jsonl | jq -c 'select(.Record == "event")' > events.inspect.jsonl
```

Show only the parse summary of a stream:

```sh
cat session.jsonl | rust-inspect-jsonl session inspect-session --session-log - --summary-only
```

### `session summarize-session`

Writes one `session` record with `FirstTimestamp`, `LastTimestamp`, `DurationMs`, `PayloadChars`, record counts by `Dialects` and `EventTypes`, call and result counts by tool in `Tools`, and `UsageTotals`.

`UsageTotals` sums the top-level non-negative integer counters of `Usage`. Records that repeat the usage of one request, recognized by an equal `message.id` or an unchanged Codex `total_token_usage`, count once with the last value. At most 4096 recent requests are remembered, and names beyond 4096 distinct ones are grouped under `(other)`.

```sh
rust-inspect-jsonl session summarize-session --session-log file://session.jsonl
```

### `session profile` and `session normalize`

```sh
rust-inspect-jsonl session profile --session-log file://session.jsonl
rust-inspect-jsonl session normalize --session-log file://session.jsonl
```

Use one log per agent session. Both commands read to EOF and write one report
followed by the parse summary. For clojure-ccboard or rust-agent-cockpit, read
the default NDJSON output of `normalize`, select `Record == "normalized"` and
check `SchemaVersion == 1`. Join calls to turns within that report by `Turn`.
Use the session and agent IDs to distinguish logs, with a caller-supplied
source key when IDs are absent. No prompts, arguments or tool outputs are exported.

#### Report schema v1

| Field | JSON type and meaning |
|-------|-----------------------|
| `Record`, `SchemaVersion` | String `normalized` or `profile` and integer `1` |
| `Session` | Object containing metadata, timing, counts and usage |
| `Turns` | Array in log order. Each object has a one-based integer `Turn`, integer `CallCount`, `Timing` and `Usage` |
| `ToolCalls` | Normalized report only. Array of calls in start record order |
| `LongestCalls` | Profile only. Up to ten timed calls by descending duration, ties in log order |

`Session` includes `Timing`, `Usage`, integer `CallCount` and `UntimedCalls`,
boolean `Truncated`, and four nullable strings. `Dialect` is the first recognized
dialect (`claude` or `codex`). `SessionId` comes from Claude `sessionId` or
Codex session metadata `id`. `AgentId` uses `agentId`, payload `agent_id`
or the Codex thread spawn nickname. `ParentSessionId` uses the Codex thread
spawn parent thread ID. With `--redact`, these three IDs and call IDs are
null and tool names are pseudonyms.

Each call has integer `Turn`, string `ToolName`, nullable string `CallId`,
one-based integer `CallLine`, nullable integer `ResultLine`, and nullable
integer `StartMs`, `EndMs` and `DurationMs`. The first matching result closes
the latest pending call with that dialect and ID. A missing result or timestamp,
or an end before the start, leaves duration null and increments `UntimedCalls`.
Such calls contribute no measured wait.

#### Timing and usage

Claude user prompts start turns. Messages containing tool results continue
the turn. Codex `task_started` or a user prompt starts a turn, with adjacent
prompt echoes grouped together. Logs beginning mid-turn get an implicit turn
at the first observed work. A late result extends the originating turn.
Session timing spans all valid timestamps, including gaps between turns.
Each turn spans its own observed timestamps.

| `Timing` field | Meaning |
|----------------|---------|
| `StartMs`, `EndMs` | Earliest and latest Unix milliseconds |
| `DurationMs` | End minus start |
| `PeakConcurrency` | Maximum number of simultaneous calls |
| `ToolWaitMs` | Wall time with one or more calls outstanding |
| `ParallelMs` | Portion of wait with at least two calls outstanding |
| `IdleMs`, `LongestIdleMs` | Total and longest contiguous time outside measured calls, including leading and trailing gaps |

All timing fields are integers. Without valid timestamps the bounds, duration
and idle fields are null and the other metrics are zero. Intervals include the
start and exclude the end. Two calls spanning seconds 1 to 4 and 2 to 5 in a
six-second turn give 4000 ms wait, 2000 ms parallel and 2000 ms idle.
Idle time can include model generation, user input or unobserved work.
Wait measures elapsed time between log records and can include scheduling delays.

`Usage` is an object with optional nonnegative integer counters
`input_tokens`, `output_tokens`, `cached_input_tokens`, `cache_read_input_tokens`,
`cache_creation_input_tokens` and `reasoning_output_tokens`. Codex contributes
`last_token_usage` from token counts. For repeated Claude message IDs or
Codex cumulative snapshots, the latest nonempty usage replaces the earlier
contribution. Session counters sum the turn counters.

Reports retain up to 4096 turns, 16384 calls and 4096 recent usage IDs.
`Truncated` flags turn or call overflow, usage ID eviction, or oversized
metadata or tool names. IDs longer than 1024 bytes are omitted and oversized
tool names become `(other)`. Treat truncated metrics as partial. The parse
summary covers the entire input.

### `session list-top-events`

Lists the `event` records with the highest value of one `Usage` counter, best first, with a `Rank` field. Records of the same request appear once, and ties keep log order.

- `--usage-key`: top-level counter to rank by (default `output_tokens`). Events without it are left out.
- `--max-items`: number of records, from 1 to 10000 (default `10`).

```sh
rust-inspect-jsonl session list-top-events --session-log file://session.jsonl --usage-key input_tokens --max-items 5
```

### `session list-top-payloads`

Lists the largest payloads by `Payload.Chars` as `payload` records with a `Rank` field. Ties keep log order.

- `--max-items`: number of records, from 1 to 10000 (default `10`).

```sh
rust-inspect-jsonl session list-top-payloads --session-log file://session.jsonl
```

### `session get-timeline`

Streams one `timeline` record per event in log order, with `ElapsedMs` since the first usable timestamp and `DeltaMs` since the previous one. Both can be negative when a log is out of order, and are `null` for a record without a usable timestamp.

```sh
rust-inspect-jsonl session get-timeline --session-log file://session.jsonl
```

Time calculations accept RFC 3339 strings and Unix epoch numbers. A number below 100000000000 in magnitude is read as seconds, and any other as milliseconds.

### `session merge-sessions`

Streams the `event` records of several logs in time order, each with a `Source` field, then one `summary` per log. Only one event per log is held in memory. Events keep the order of their own log, an event without a usable timestamp takes the latest time already seen in its log, and ties follow the argument order.

- `--session-logs`: one or more inputs in the form `--session-log` takes; stdin can appear once. `Source` is the input as given, or `inline-<n>` for literal JSONL text.

```sh
rust-inspect-jsonl session merge-sessions --session-logs file://claude.jsonl file://codex.jsonl
```

## Verification

```sh
nix develop --command make check
nix fmt -- --check
nix flake check
nix develop --command make audit
nix develop --command cargo publish --locked --dry-run
```

## Release

After CI passes on `master`, trigger [release.yml](.github/workflows/release.yml) with a `patch`, `minor`, or `major` bump. The workflow requires the latest CI run of the released commit to have succeeded, validates the SemVer version, runs `make check` and `cargo publish --locked --dry-run`, builds the release binaries, pushes the version commit and annotated tag atomically, publishes to crates.io via OIDC Trusted Publishing, and creates a GitHub Release with the binaries and generated notes, which serve as the changelog.

```sh
gh workflow run release.yml --repo conao3/rust-inspect-jsonl --ref master -f version_bump=patch
```

## License

Apache-2.0. See [LICENSE](LICENSE).
