# CLI Reference and Schema

## Installation Options

Each [GitHub Release](https://github.com/conao3/rust-inspect-jsonl/releases) provides prebuilt archives with SHA-256 checksums for `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, and `aarch64-apple-darwin`.

## Grammar

The CLI uses an AWS CLI-style grammar: `rust-inspect-jsonl [global options] <command> <subcommand> [--parameter value ...]`.

- Parameters are named `--kebab-case` options with no positional arguments. Every boolean flag has a `--no-` form (`--strict` / `--no-strict`); the last flag wins.
- `file://` is a literal prefix stripped from known non-enum option values (no percent-decoding and no `~` expansion; non-streamed parameter files are capped at 16 MiB). For `--session-log` and `--session-logs`, `file://<path>` streams the file line by line, `-` reads stdin (`file:///dev/stdin` also works), and any other value is parsed as literal JSONL (with a `did you mean file://...` hint if a bare existing path fails as non-JSONL).
- Global options: `--output json|text|table` (default `json`), `--debug` / `--no-debug` (also reports each skipped line on stderr), `--version`.
- Trailing `help` works at every hierarchy level: `rust-inspect-jsonl help`, `rust-inspect-jsonl session help`, `rust-inspect-jsonl session inspect-session help`.

### Exit Codes

| Code | Meaning |
| --- | --- |
| `0` | Success, including clean early exit when downstream closes stdout (`BrokenPipe`) |
| `252` | CLI syntax or parameter error, including a `file://` path that cannot be opened or is a directory |
| `254` | Mid-stream log read error, a log with non-empty lines of which none is a JSON object, or any skipped line under `--strict` |
| `255` | Output write failure (other than `BrokenPipe`) or unexpected internal error |

## Streaming and Output Formats

Every `session` command writes a sequence of records instead of buffering one JSON document until EOF. `Record` names the type of each record, and the output ends with one `summary` record per log:

```json
{"Record":"summary","SchemaVersion":1,"ParsedLines":2,"SkippedCount":0,"SkippedLines":[]}
```

`SchemaVersion` identifies the record schema independently of the crate version and increases when a field is removed or changes meaning.

- `--output json` writes NDJSON: one compact JSON object per record, flushed per record when reading stdin or writing to a terminal.
- `--output text` writes one tab-separated line per record in JSON field order, expanding `Payload` fields inline. Lists join with `,`, objects format as `key=value`, deeper values format as compact JSON, and missing or empty values format as `None`.
- `--output table` draws a box per record titled with the command name or `Summary` and omits empty nested objects such as `Usage`.
- `text` and `table` escape ASCII/C1 control characters, Unicode bidirectional controls (`U+061C`, `U+200E`, `U+200F`, `U+202A..U+202E`, `U+2066..U+2069`), line/paragraph separators (`U+2028`, `U+2029`), and `U+FEFF`.
- If every non-empty line is invalid, the CLI writes its records before exiting with code `254`. An empty, ASCII-whitespace-only, or UTF-8-BOM-only log succeeds with `ParsedLines: 0`.

### Memory Bounds

Logs are read one line at a time, including a final line without a newline.

| State | Limit |
| --- | --- |
| Line buffer | `--max-line-bytes` (default 64 MiB); longer lines are discarded as skipped, and the buffer shrinks back to 64 KiB afterward |
| `SkippedLines` | First 1000 entries; `SkippedCount` counts all skipped lines |
| Tool calls awaiting a result | 16384 most recent per dialect |
| Completed tool calls kept for repeated results | 1024 most recently used per dialect |

A tool call whose ID or name exceeds 1024 bytes is reported without pairing it to its result.

## Shared Command Parameters

- `--session-log`: JSONL session log (`file://<path>`, `-` or `file:///dev/stdin` for stdin, or literal JSONL). `merge-sessions` takes `--session-logs` instead.
- `--max-line-bytes`: longest accepted line in bytes, excluding its newline (default `67108864`).
- `--strict` / `--no-strict`: exit with `254` after normal output if any line was skipped.
- `--redact` / `--no-redact`: replace tool names with `tool-1`, `tool-2`, etc., string values inside `Usage` with `[REDACTED]`, and `Source` with `source-1`, `source-2`, etc. Timestamps, event types, payload kinds, `Usage` keys, numbers, and stderr messages remain unchanged.

## Normalization Rules (`session inspect-session`)

Supports `--summary-only` / `--no-summary-only` to omit event records and skip tool-call tracking while keeping identical counts and exit status.

- **Input framing**: strips a leading UTF-8 BOM (`U+FEFF`) on line 1, reports UTF-16 LE/BE BOMs explicitly in `SkippedLines`, treats ASCII-whitespace-only lines as blank, and recovers after invalid UTF-8, malformed JSON, overlong lines, and non-object JSON values.
- **`Dialect`**: `codex` for records with a `payload` object or a Codex tool type, `claude` for records with a `message` object, `sessionId`, or type `user`/`assistant`, and `unknown` otherwise.
- **`Timestamp`**: first string or number among `timestamp`, `created_at`, and `createdAt`, passed through unchanged.
- **`EventType`**: outer record type (`response_item` stays `response_item` for Codex; `Payload.Kind` distinguishes inner types).
- **Parallel tools**: `ToolNames` lists every resolved tool name in order, and `Payload.Kinds` lists every typed content item. `ToolName` and `Payload.Kind` hold the first entries.
- **`ToolName` resolution**: pairs Claude tool calls (`tool_use`, `server_tool_use`, `mcp_tool_use`) with tool results (`tool_result`, `mcp_tool_result`, `*_tool_result`) via `id` / `tool_use_id`, and pairs Codex tool calls (`function_call`, `custom_tool_call`, `local_shell_call`, `web_search_call`, `mcp_tool_call`) with `*_output` via `call_id` (falling back to `id`). Built-in Codex calls without an explicit `name` resolve to `"local_shell"` or `"web_search"`. Repeated results with the same ID resolve to the same name.
- **`Usage` invariant**: always an unaggregated JSON object (`{}` when absent or `null`). If outer `"usage"` is `null`, falls back to `message.usage`, `payload.usage`, or Codex `token_count` `payload.info.last_token_usage` (never cumulative `total_token_usage`).
- **`Payload.Chars` sizing** (Unicode scalar values, not UTF-8 bytes):
  - `text`, `input_text`, `output_text`, `summary_text`, `reasoning_text`: scalar count of `text`.
  - Claude `thinking`: scalar count of `thinking` only (`signature` excluded); `redacted_thinking` counts as `0`.
  - Claude `tool_use` (`server_tool_use`, `mcp_tool_use`): full serialized JSON scalar count of `input` (or string scalar count when `input` is a string).
  - Claude `tool_result`: sum of content blocks when `content` is an array, or direct scalar count of `content`.
  - Codex tool records: measures `arguments` (`function_call`, `mcp_tool_call`), `input` (`custom_tool_call`), `action` (`local_shell_call`, `web_search_call`), or `output` (`*_output`).
  - Codex `reasoning`: measures non-empty `content`, falling back to `summary` items (`encrypted_content` excluded).
  - Fallback objects and primitives: compact JSON serialized scalar count.

## Report Schema v1 (`session profile` and `session normalize`)

Both commands read one log per agent session to EOF and write one report followed by the parse summary. For downstream consumers (`clojure-ccboard`, `rust-agent-cockpit`), select `Record == "normalized"`, check `SchemaVersion == 1`, and join calls to turns by `Turn`. No prompts, arguments, or tool outputs are exported.

| Field | JSON type and meaning |
| --- | --- |
| `Record`, `SchemaVersion` | String `normalized` or `profile` and integer `1` |
| `Session` | Metadata (`Dialect`, `SessionId`, `AgentId`, `ParentSessionId`), `Timing`, `Usage`, `CallCount`, `UntimedCalls`, `Truncated` |
| `Turns` | Array in log order with one-based integer `Turn`, `CallCount`, `Timing`, and `Usage` |
| `ToolCalls` | Normalized report only. Array of calls in start record order (`Turn`, `ToolName`, `CallId`, `CallLine`, `ResultLine`, `StartMs`, `EndMs`, `DurationMs`) |
| `LongestCalls` | Profile only. Up to 10 timed calls by descending duration, ties in log order |

With `--redact`, `SessionId`, `AgentId`, `ParentSessionId`, and `CallId` are `null`, and tool names become pseudonyms.

### Timing and Usage Fields

| `Timing` field | Meaning |
| --- | --- |
| `StartMs`, `EndMs` | Earliest and latest Unix milliseconds |
| `DurationMs` | End minus start |
| `PeakConcurrency` | Maximum number of simultaneous calls |
| `ToolWaitMs` | Wall time with one or more calls outstanding |
| `ParallelMs` | Portion of wait with at least two calls outstanding |
| `IdleMs`, `LongestIdleMs` | Total and longest contiguous time outside measured calls, including leading and trailing gaps |

Intervals include the start and exclude the end. Reports retain up to 4096 turns, 16384 calls, and 4096 recent usage IDs; `Truncated` flags overflow, eviction, or oversized IDs/names (> 1024 bytes).

`Usage` tracks optional non-negative integer counters: `input_tokens`, `output_tokens`, `cached_input_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`, and `reasoning_output_tokens`. Repeated Claude `message.id` values or Codex cumulative snapshots replace the earlier contribution with the latest non-empty value.

## Other Commands

- **`session summarize-session`**: writes one `session` record with `FirstTimestamp`, `LastTimestamp`, `DurationMs`, `PayloadChars`, `Dialects`, `EventTypes`, `Tools`, and deduplicated `UsageTotals` (up to 4096 recent requests; names beyond 4096 group under `(other)`).
- **`session list-top-events`**: `--usage-key` (default `output_tokens`), `--max-items` (`1..10000`, default `10`).
- **`session list-top-payloads`**: `--max-items` (`1..10000`, default `10`).
- **`session get-timeline`**: accepts RFC 3339 strings and Unix epoch numbers (`|n| < 100000000000` treated as seconds, otherwise milliseconds).
- **`session merge-sessions`**: `--session-logs` accepts one or more log inputs (stdin at most once); holds only one event per log in memory.

## Verification and Release

```sh
nix develop --command make check
nix fmt -- --check
nix flake check
nix develop --command make audit
nix develop --command cargo publish --locked --dry-run
```

After CI passes on `master`, trigger [release.yml](../.github/workflows/release.yml) with a `patch`, `minor`, or `major` bump:

```sh
gh workflow run release.yml --repo conao3/rust-inspect-jsonl --ref master -f version_bump=patch
```
