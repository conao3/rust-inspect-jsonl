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
  <a href="#quick-start">Quick start</a> |
  <a href="#before-and-after">Before and after</a> |
  <a href="#commands">Commands</a> |
  <a href="#key-capabilities">Capabilities</a> |
  <a href="#documentation">Docs</a> |
  <a href="#development">Development</a>
</p>

# inspect-jsonl

Raw Claude Code and OpenAI Codex JSONL session logs bury timestamps, token usage, and payload sizes inside dialect-specific wrappers (`message.content`, `payload`, `token_count.info.last_token_usage`), omit tool names on result records (`tool_result`, `function_call_output`), and mix thinking signatures or encrypted blobs into raw byte counts. **inspect-jsonl** streams normalized NDJSON records, session summaries, concurrency profiles, and merged timelines from any Claude or Codex log in constant bounded memory.

## Quick start

Install from crates.io with Cargo, run directly with Nix, or download prebuilt binaries from [GitHub Releases](https://github.com/conao3/rust-inspect-jsonl/releases):

```sh
cargo install rust-inspect-jsonl
# or: nix run github:conao3/rust-inspect-jsonl -- session inspect-session --session-log file://session.jsonl
```

Stream normalized event records and a final parse summary from a log file (or `-` for stdin):

```sh
rust-inspect-jsonl session inspect-session --session-log file://session.jsonl
```

## Before and after

Input (`session.jsonl`):

```json
{"type":"assistant","timestamp":"2026-02-27T09:36:33Z","message":{"usage":{"input_tokens":120,"output_tokens":45},"content":[{"type":"thinking","thinking":"Inspect lib.rs","signature":"sig_demo"},{"type":"tool_use","id":"toolu_01","name":"Read","input":{"file_path":"src/lib.rs"}}]}}
{"type":"user","timestamp":"2026-02-27T09:36:34Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_01","content":"pub mod session;\n"}]}}
```

Output (stdout, NDJSON):

```json
{"Record":"event","LineNumber":1,"Timestamp":"2026-02-27T09:36:33Z","Dialect":"claude","EventType":"assistant","ToolName":"Read","ToolNames":["Read"],"Usage":{"input_tokens":120,"output_tokens":45},"Payload":{"Kind":"thinking","Kinds":["thinking","tool_use"],"Chars":40}}
{"Record":"event","LineNumber":2,"Timestamp":"2026-02-27T09:36:34Z","Dialect":"claude","EventType":"user","ToolName":"Read","ToolNames":["Read"],"Usage":{},"Payload":{"Kind":"tool_result","Kinds":["tool_result"],"Chars":17}}
{"Record":"summary","SchemaVersion":1,"ParsedLines":2,"SkippedCount":0,"SkippedLines":[]}
```

## Commands

All commands follow the AWS CLI-style grammar `rust-inspect-jsonl [global options] session <subcommand> [--parameter value ...]` with `--output json|text|table`, `--strict`, `--redact`, and `--max-line-bytes`.

| Subcommand | Purpose |
| --- | --- |
| `session inspect-session` | Stream one normalized `event` record per JSON object, plus a trailing `summary` (or `--summary-only`). |
| `session summarize-session` | Aggregate timestamps, duration, `PayloadChars`, dialect/event counts, tool call counts, and deduplicated `UsageTotals`. |
| `session profile` | Measure per-turn and session concurrency (`PeakConcurrency`, `ToolWaitMs`, `ParallelMs`, `IdleMs`) and top 10 `LongestCalls`. |
| `session normalize` | Export normalized `SchemaVersion: 1` session, turn, and tool-call reports without prompts or tool payloads. |
| `session list-top-events` | Rank top events by a `Usage` counter (`--usage-key`, default `output_tokens`). |
| `session list-top-payloads` | Rank largest payloads by `Payload.Chars`. |
| `session get-timeline` | Stream `ElapsedMs` and `DeltaMs` per event from RFC 3339 or Unix epoch timestamps. |
| `session merge-sessions` | K-way merge multiple Claude and Codex logs in timestamp order (`--session-logs`). |

Example: summarize a session or merge two agent logs:

```sh
rust-inspect-jsonl session summarize-session --session-log file://session.jsonl
rust-inspect-jsonl session merge-sessions --session-logs file://claude.jsonl file://codex.jsonl
```

## Key capabilities

- **Cross-dialect normalization**: Auto-detects `claude` and `codex` logs, resolves tool names onto `tool_result` / `*_output` records, and handles parallel tool calls via `ToolNames` and `Payload.Kinds`.
- **Accurate payload and usage accounting**: Counts Unicode scalar values excluding thinking signatures and encrypted reasoning blobs, and deduplicates repeated usage snapshots by `message.id` or Codex `total_token_usage`.
- **Bounded-memory streaming**: Reads one line at a time (default 64 MiB cap), caps pending tool-call tracking, and supports clean early exit on `BrokenPipe`.
- **Safe sharing with `--redact`**: Replaces tool names and source paths with deterministic pseudonyms (`tool-1`, `source-1`) and strips session/agent/call IDs while preserving timing and token numbers.
- **Structured output modes**: Supports NDJSON (`json`), tab-separated (`text`), and boxed (`table`) formats with control-character and bidi escaping.

## Documentation

- [CLI grammar, exit codes, normalization rules, report schema v1, and release guide](docs/reference.md)

## Development

```sh
nix develop
nix develop --command make check
nix fmt -- --check
nix flake check
```

See [docs/reference.md](docs/reference.md) for `make audit`, dry-run publishing, and the maintainer release workflow.

## License

Apache-2.0. See [LICENSE](LICENSE).
