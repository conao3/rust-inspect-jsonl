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

`rust-inspect-jsonl` reads a Claude or Codex JSONL session log and turns each JSON line into a normalized event: line number, timestamp, event type, tool name, token usage, and payload kind and length.

The CLI takes input in the AWS CLI grammar: `rust-inspect-jsonl [global options] <command> <subcommand> [--parameter value ...]`.

```sh
rust-inspect-jsonl session inspect-session --session-log file://session.jsonl
cat session.jsonl | rust-inspect-jsonl session inspect-session --session-log -
```

The output is NDJSON, so you can pipe it into `jq`. See [`session inspect-session`](#session-inspect-session) for the event format.

## Install and develop

Install from crates.io with Cargo:

```sh
cargo install rust-inspect-jsonl
```

The repository ships a Nix flake with a dev shell for the Rust toolchain.

```sh
nix develop
cargo run -- session inspect-session --session-log file://session.jsonl
```

## Grammar

- Parameters are named `--kebab-case` options. The CLI takes no positional arguments.
- A value starting with `file://` names a file to read. For `--session-log`, `-` reads stdin (`file:///dev/stdin` also works), and any other value is literal JSONL.
- Global options: `--output json|text|table` (default `json`), `--debug` (also reports each skipped line on stderr), `--version`.
- `help` works at each level: `rust-inspect-jsonl help`, `rust-inspect-jsonl session help`, `rust-inspect-jsonl session inspect-session help`.

Exit codes:

| Code | Meaning |
|------|---------|
| `0` | Success |
| `252` | Syntax or parameter error, including a `file://` path the CLI cannot open |
| `254` | Input read error, or the log has non-empty lines but none is JSON |
| `255` | Other failures |

### Streaming exception

`session inspect-session` streams its result instead of printing one JSON document at the end:

- `--output json` writes NDJSON: one compact JSON object per parsed event as soon as the CLI reads its line, then one summary line.
- `--output text` and `--output table` render each record separately and escape control characters that would disrupt the layout.
- If every non-empty line is invalid, the CLI writes the summary before exiting with code `254`. An empty or blank-only log succeeds.

The inspector reads file and stdin input one line at a time, including a final line without a newline. It retains the input buffer up to the largest line seen, plus skipped-line diagnostics and IDs of observed tool calls still awaiting a result. It does not accumulate parsed events. `--summary-only` also skips tracking tool calls.

## Commands

### `session inspect-session`

```sh
rust-inspect-jsonl session inspect-session --session-log file://session.jsonl
```

Parameters:

- `--session-log`: the raw JSONL session log (literal JSONL, `file://<path>`, or `-` for stdin).
- `--summary-only`: omit events and print only the summary, with the same counts, diagnostics, and exit status.

Output: one event per valid JSON line, then a summary. The inspector skips blank lines and recovers after invalid JSON or UTF-8; `SkippedLines` lists their original line numbers and errors.

- `ToolName` on a result is resolved from a preceding Claude `tool_use` or Codex `function_call` / `custom_tool_call` with the matching ID. If a record contains multiple tools, the first identifiable name is shown. An unmatched, unnamed result has `ToolName: null`.
- `Usage` comes from the recorded usage without aggregation. For Codex `token_count` records, the CLI uses `last_token_usage` rather than the cumulative `total_token_usage`. It does not sum tokens, calculate costs, or reinterpret timestamps.
- For recognized Codex tool records, `Payload` describes the arguments or result rather than counting the wrapping object.

```json
{"LineNumber":1,"Timestamp":"2026-02-27T09:36:33Z","EventType":"assistant","ToolName":null,"Usage":{"input_tokens":123,"output_tokens":45,"cache_read_input_tokens":1000},"Payload":{"Kind":"text","Chars":320}}
{"ParsedLines":1,"SkippedLines":[]}
```

Keep only the events:

```sh
rust-inspect-jsonl session inspect-session --session-log file://session.jsonl | jq -c 'select(has("LineNumber"))' > events.inspect.jsonl
```

Show just the parse summary of a stream:

```sh
cat session.jsonl | rust-inspect-jsonl session inspect-session --session-log - --summary-only
```

## Verification

```sh
nix develop -c cargo fmt --check
nix develop -c cargo check
nix develop -c cargo clippy --all-targets -- -D warnings
nix develop -c cargo test
```

## Release

After CI passes on `master`, run [release.yml](.github/workflows/release.yml)
with a `patch`, `minor`, or `major` bump. The workflow verifies the package,
pushes the version commit and tag together, publishes to crates.io using
OIDC Trusted Publishing, and creates a GitHub Release with generated notes.

```sh
gh workflow run release.yml --repo conao3/rust-inspect-jsonl --ref master -f version_bump=patch
```

## License

Apache-2.0. See [LICENSE](LICENSE).
