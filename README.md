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
{"LineNumber":1,"Timestamp":"2026-02-27T09:36:33Z","EventType":"assistant","ToolName":"Read","Usage":{"input_tokens":120,"output_tokens":45},"Payload":{"Kind":"thinking","Chars":40}}
{"LineNumber":2,"Timestamp":"2026-02-27T09:36:34Z","EventType":"user","ToolName":"Read","Usage":{},"Payload":{"Kind":"tool_result","Chars":17}}
{"ParsedLines":2,"SkippedLines":[]}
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

The repository ships a Nix flake with the package, checks, formatter, and Rust development shell:

```sh
nix develop
cargo run -- session inspect-session --session-log file://session.jsonl
```

## Grammar

The CLI uses an AWS CLI-style grammar: `rust-inspect-jsonl [global options] <command> <subcommand> [--parameter value ...]`.

- Parameters are named `--kebab-case` options. The CLI takes no positional arguments.
- `file://` is a literal prefix stripped from known non-enum option values (no percent-decoding and no `~` expansion; non-streamed parameter files are capped at 16 MiB). For `--session-log`, `file://<path>` streams the file line by line, `-` reads stdin (`file:///dev/stdin` also works), and any other value is parsed as literal JSONL (with a `did you mean file://...` hint if a bare existing path fails as non-JSONL).
- Global options: `--output json|text|table` (default `json`), `--debug` (also reports each skipped line on stderr), `--version`.
- Trailing `help` works at every hierarchy level: `rust-inspect-jsonl help`, `rust-inspect-jsonl session help`, `rust-inspect-jsonl session inspect-session help`.

Exit codes:

| Code | Meaning |
|------|---------|
| `0` | Success, including clean early exit when downstream closes stdout (`BrokenPipe`) |
| `252` | CLI syntax or parameter error, including a `file://` path that cannot be opened or is a directory |
| `254` | Mid-stream `--session-log` read error, or the log has non-empty lines and none is valid JSON |
| `255` | Output write failure (other than `BrokenPipe`) or unexpected internal error |

### Streaming exception

`session inspect-session` streams its result instead of buffering one JSON document until EOF:

- `--output json` writes NDJSON directly to a buffered stdout writer (flushing per record when reading stdin or writing to a terminal): one compact JSON object per parsed event, followed by one summary line.
- `--output text` and `--output table` render each record separately and escape ASCII/C1 control characters, Unicode bidirectional controls (`U+061C`, `U+200E`, `U+200F`, `U+202A..U+202E`, `U+2066..U+2069`), line/paragraph separators (`U+2028`, `U+2029`), and `U+FEFF`.
- If every non-empty line is invalid, the CLI writes the summary before exiting with code `254`. An empty, ASCII-whitespace-only, or UTF-8-BOM-only log succeeds with `ParsedLines: 0`.

The inspector reads file and stdin input one line at a time, including a final line without a newline, and shrinks its line buffer back to 64 KiB after oversized lines. It retains skipped-line diagnostics and IDs of observed tool calls still awaiting their first result, without accumulating parsed events. `--summary-only` skips event emission and tool-call tracking.

## Commands

### `session inspect-session`

```sh
rust-inspect-jsonl session inspect-session --session-log file://session.jsonl
cat session.jsonl | rust-inspect-jsonl session inspect-session --session-log -
```

Parameters:

- `--session-log`: raw JSONL session log (`file://<path>`, `-` or `file:///dev/stdin` for stdin, or literal JSONL text).
- `--summary-only`: omit event records and print only the final summary with identical counts, diagnostics, and exit status.

Normalization rules:

- **Input framing**: strips a leading UTF-8 BOM (`U+FEFF`) on line 1, reports UTF-16 LE/BE BOMs explicitly in `SkippedLines`, treats ASCII-whitespace-only lines as blank, and recovers after invalid UTF-8 or malformed JSON lines.
- **`ToolName` resolution**: pairs Claude tool calls (`tool_use`, `server_tool_use`, `mcp_tool_use`) with tool results (`tool_result`, `mcp_tool_result`, `*_tool_result`) via `id` / `tool_use_id`, and pairs recognized Codex tool calls (`function_call`, `custom_tool_call`, `local_shell_call`, `web_search_call`, `mcp_tool_call`) with their `*_output` counterparts via `call_id` (falling back to `id`). Built-in Codex calls without an explicit `name` resolve to `"local_shell"` or `"web_search"`. Call IDs are consumed on the first matching result, so duplicate result records with the same ID resolve to `ToolName: null` unless the result carries its own tool name.
- **`Usage` invariant**: always an unaggregated JSON object (`{}` when absent or `null`). If an outer `"usage"` field is `null`, lookup falls back to `message.usage`, `payload.usage`, or Codex `token_count` `payload.info.last_token_usage` (never cumulative `total_token_usage`).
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
rust-inspect-jsonl session inspect-session --session-log file://session.jsonl | jq -c 'select(has("LineNumber"))' > events.inspect.jsonl
```

Show only the parse summary of a stream:

```sh
cat session.jsonl | rust-inspect-jsonl session inspect-session --session-log - --summary-only
```

## Verification

```sh
nix develop --command make check
nix fmt -- --check
nix build --no-link
nix develop --command cargo publish --locked --dry-run
```

## Release

After CI passes on `master`, trigger [release.yml](.github/workflows/release.yml) with a `patch`, `minor`, or `major` bump. The workflow validates the SemVer version, runs `make check` and `cargo publish --locked --dry-run`, pushes the version commit and annotated tag atomically, publishes to crates.io via OIDC Trusted Publishing, and creates a GitHub Release with generated notes.

```sh
gh workflow run release.yml --repo conao3/rust-inspect-jsonl --ref master -f version_bump=patch
```

## License

Apache-2.0. See [LICENSE](LICENSE).
