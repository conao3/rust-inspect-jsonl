# AGENTS.md

Development guide for coding agents working in `conao3/rust-inspect-jsonl`.

## Architecture and module boundaries

- `src/lib.rs`: public library crate root exposing the modules below for both the CLI binary and in-process integration/property tests.
- `src/main.rs`: thin `clap` CLI entrypoint (`rust-inspect-jsonl`), subcommand dispatch, `--session-log` source opening (`-`, `file:///dev/stdin`, `file://<path>`, or inline JSONL), buffered stdout streaming, `BrokenPipe` handling, bare file path hint on exit `254`, and the single `std::process::exit` call site.
- `src/grammar.rs`: AWS CLI-style argument preparation (`prepare`) and `pascal_case` helper. Expands `file://` values (including `file:///dev/stdin`, capped at 16 MiB) strictly for known non-enum, non-boolean, non-streamed long options before `--`, rewrites a trailing `help` token on leaf operations to `--help`, and keeps the last of opposing `--flag` / `--no-flag` tokens across command levels.
- `src/session.rs`: pull-based JSONL stream `Inspector` with a line length limit, its callback wrapper `inspect`, the `Event` and `Summary` record schema (`SCHEMA_VERSION`), dialect detection, UTF-8/UTF-16 BOM handling, Claude and Codex tool call/result pairing (`ToolCalls`), unaggregated `Usage` object extraction (`find_usage`), and Unicode scalar payload sizing (`payload_info`, `serialized_chars`).
- `src/report.rs`: accumulators for `summarize-session` (`SessionTotals`), `list-top-*` (`TopList`), and `get-timeline` (`Timeline`).
- `src/merge.rs`: k-way merge for `merge-sessions` that holds one event per log.
- `src/redact.rs`: `--redact` pseudonyms applied to an `Event` before it reaches a report or the output.
- `src/timestamp.rs`: RFC 3339 and Unix epoch conversion for time calculations. Output always keeps the original timestamp value.
- `src/bounded.rs`: LRU map behind every table keyed by log-supplied IDs.
- `src/output.rs`: single-record formatters for `--output json|text|table` (`write_json_line`, `render_line`), terminal control/bidi/separator escaping (`visible`, `is_unsafe_terminal_char`), and Unicode display-width alignment.
- `src/error.rs`: `Error` (`Parameter` -> `252`, `Target` -> `254`, `Other` -> `255`), `std::error::Error` implementation, and panic-free stderr line helper (`write_stderr_line`, avoiding `eprintln!`).

## CLI grammar and exit codes

- Follow AWS CLI-style grammar: `--kebab-case` named options only, no positional arguments, and `help` at the end of any command level.
- Give every boolean flag a `--no-` counterpart.
- `--session-log` and `--session-logs` are listed in `streamed` passed to `grammar::prepare` so `file://<path>` logs are read line by line rather than slurped into `argv`.
- Preserve exit codes:
  - `0`: valid run (including empty/blank/UTF-8-BOM-only input) or downstream `BrokenPipe`.
  - `252`: CLI syntax error, invalid option value, or unreadable/directory `file://` parameter.
  - `254`: mid-stream input read error, non-empty input with zero JSON object lines, or any skipped line under `--strict` (emit the summary record before exiting for the last two).
  - `255`: non-`BrokenPipe` output write error or unexpected failure.

## Output schema and limits

- Every record starts with `Record`, and each command ends with one `summary` record per log. Adding a field keeps `SCHEMA_VERSION`; removing a field or changing its meaning increments it.
- Limit every collection that grows with log content, and report truncation (`SkippedCount`, `(other)`).

## Testing conventions

- Keep unit tests close to internal helpers in `src/{grammar,session,output}.rs` using `rust-inspect-jsonl` domain vocabulary.
- Place black-box subprocess tests in `tests/cli.rs` (use `TempFile` RAII cleanup guards and tolerate `BrokenPipe` when feeding stdin to early-exiting commands).
- Place in-process failure injection and deterministic seeded property-based tests in `tests/properties.rs` without adding external test crates unless explicitly approved.
- Store anonymized real-shape dialect samples in `tests/fixtures/` (`claude-sample.jsonl`, `codex-sample.jsonl`) with zero secrets or high-entropy tokens.

## Style and language rules

- Write all code, comments, commit messages, errors, and documentation in English.
- Keep `edition = "2024"`, `rust-version = "1.85"`, and `rustfmt.toml` (`style_edition = "2024"`).
- Do not use `U+30FB`, `U+00B7`, or `U+2014` in repository files.

## Verification

Run inside the Nix development environment (on shared hosts, cap parallel Cargo jobs with `CARGO_BUILD_JOBS=4`):

```sh
nix develop --command make check
nix fmt -- --check
nix flake check
nix develop --command make audit
nix develop --command cargo publish --locked --dry-run
```

`make audit` runs `cargo-deny` with `deny.toml` and downloads the RustSec advisory database.

## Release

Releases run exclusively via `.github/workflows/release.yml` (`workflow_dispatch` on `master` with `version_bump` set to `patch`, `minor`, or `major`). It requires a successful `ci.yml` run for the commit, attaches prebuilt binaries to the GitHub Release, and uses its generated notes as the changelog. It publishes to crates.io through GitHub Actions OIDC Trusted Publishing. Never push tags or run `cargo publish` manually from a local checkout.

Use only actions listed in `.github/workflows/actions.lock`, and regenerate it with `gh actions-lock` after changing an action or its version.
