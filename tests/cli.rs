use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str) -> Self {
        let tmpdir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        fs::create_dir_all(&tmpdir).unwrap();
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = tmpdir.join(format!("{name}-{}-{seq}.jsonl", std::process::id()));
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rust-inspect-jsonl"))
}

fn inspect() -> Command {
    let mut command = binary();
    command.args(["session", "inspect-session"]);
    command
}

fn run_stdin(input: &[u8], source: &str, args: &[&str]) -> Output {
    let mut child = inspect()
        .args(["--session-log", source])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    thread::scope(|scope| {
        let writer = scope.spawn(move || {
            let result = stdin.write_all(input);
            drop(stdin);
            match result {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {}
                Err(error) => panic!("failed writing test stdin: {error}"),
            }
        });
        let output = child.wait_with_output().unwrap();
        writer.join().unwrap();
        output
    })
}

fn records(output: &Output, exit_code: i32) -> Vec<Value> {
    assert_eq!(
        output.status.code(),
        Some(exit_code),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn inline_claude_calls_and_results_are_paired_by_id() {
    let input = concat!(
        r#"{"type":"assistant","timestamp":"2026-02-27T09:36:33Z","message":{"usage":{"output_tokens":45},"content":[{"type":"tool_use","id":"one","name":"Read","input":"abc"},{"type":"tool_use","id":"two","name":"Write","input":"語😊"}]}}"#,
        "\n",
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"two","content":"ok"}]}}"#,
        "\n",
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"two","content":"duplicate"},{"type":"tool_result","tool_use_id":"one","content":"done"}]}}"#,
        "\n",
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"one","content":"duplicate"}]}}"#,
    );
    let output = inspect()
        .arg(format!("--session-log={input}"))
        .output()
        .unwrap();
    let events = records(&output, 0);

    assert_eq!(
        events[0],
        json!({
            "Record": "event",
            "LineNumber": 1,
            "Timestamp": "2026-02-27T09:36:33Z",
            "Dialect": "claude",
            "EventType": "assistant",
            "ToolName": "Read", "ToolNames": ["Read", "Write"],
            "Usage": {"output_tokens": 45},
            "Payload": {"Kind": "tool_use", "Kinds": ["tool_use", "tool_use"], "Chars": 5}
        })
    );
    assert_eq!(events[1]["ToolName"], "Write");
    assert_eq!(events[2]["ToolNames"], json!(["Write", "Read"]));
    assert_eq!(events[3]["ToolName"], "Read");
    assert_eq!(
        events[4],
        json!({"Record": "summary", "SchemaVersion": 1, "ParsedLines": 4, "SkippedCount": 0, "SkippedLines": []})
    );
}

#[test]
fn codex_events_read_payloads_and_keep_usage_unaggregated() {
    let input = concat!(
        r#"{"type":"response_item","timestamp":"2026-01-01T01:02:03Z","payload":{"type":"function_call","name":"search","call_id":"one","arguments":"{}"}}"#,
        "\n",
        r#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"echo","call_id":"two","input":"語😊"}}"#,
        "\n",
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"one","content":"unrelated dialect"}]}}"#,
        "\n",
        r#"{"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"two","output":"ok"}}"#,
        "\n",
        r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"one","output":"abc"}}"#,
        "\n",
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"語😊"}]}}"#,
        "\n",
        r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1},"last_token_usage":{"input_tokens":18446744073709551615}}}}"#,
        "\n",
        r#"{"type":"event_msg","payload":{"type":"token_count","info":null}}"#,
    );
    let events = records(&run_stdin(input.as_bytes(), "-", &[]), 0);

    assert_eq!(events[0]["Timestamp"], "2026-01-01T01:02:03Z");
    assert_eq!(events[0]["EventType"], "response_item");
    assert_eq!(events[0]["ToolName"], "search");
    assert_eq!(
        events[0]["Payload"],
        json!({"Kind": "function_call", "Kinds": ["function_call"], "Chars": 2})
    );
    assert_eq!(
        events[1]["Payload"],
        json!({"Kind": "custom_tool_call", "Kinds": ["custom_tool_call"], "Chars": 2})
    );
    assert_eq!(events[2]["ToolName"], Value::Null);
    assert_eq!(events[3]["ToolName"], "echo");
    assert_eq!(events[4]["ToolName"], "search");
    assert_eq!(
        events[4]["Payload"],
        json!({"Kind": "function_call_output", "Kinds": ["function_call_output"], "Chars": 3})
    );
    assert_eq!(
        events[5]["Payload"],
        json!({"Kind": "input_text", "Kinds": ["input_text"], "Chars": 2})
    );
    assert_eq!(events[6]["Usage"], json!({"input_tokens": u64::MAX}));
    assert_eq!(events[7]["Usage"], json!({}));
    assert_eq!(
        events[8],
        json!({"Record": "summary", "SchemaVersion": 1, "ParsedLines": 8, "SkippedCount": 0, "SkippedLines": []})
    );
}

#[cfg(unix)]
#[test]
fn dev_stdin_url_streams_identical_records() {
    let input = b"{\"type\":\"user\",\"content\":\"hi\"}\n";
    let via_dash = records(&run_stdin(input, "-", &[]), 0);
    let via_dev_stdin = records(&run_stdin(input, "file:///dev/stdin", &[]), 0);
    assert_eq!(via_dash, via_dev_stdin);
}

#[test]
fn file_input_recovers_from_bad_records_and_handles_large_lines() {
    let temp = TempFile::new("synthetic");
    let raw_path = temp.path().to_path_buf();
    let text = "語".repeat(100_000);
    {
        let mut file = File::create(temp.path()).unwrap();
        file.write_all(b"{\"type\":\"user\"}\r\n\r\ninvalid\n\xff\n{\"type\":\n")
            .unwrap();
        write!(file, "{{\"type\":\"assistant\",\"content\":\"{text}\"}}").unwrap();
    }
    let output = inspect()
        .args([
            "--session-log",
            &format!("file://{}", temp.path().display()),
        ])
        .output()
        .unwrap();
    drop(temp);
    assert!(!raw_path.exists());
    let events = records(&output, 0);

    assert_eq!(events[0]["LineNumber"], 1);
    assert_eq!(events[1]["LineNumber"], 6);
    assert_eq!(
        events[1]["Payload"],
        json!({"Kind": "text", "Kinds": ["text"], "Chars": 100_000})
    );
    assert_eq!(events[2]["ParsedLines"], 2);
    let skipped = events[2]["SkippedLines"].as_array().unwrap();
    assert_eq!(
        skipped
            .iter()
            .map(|item| item["LineNumber"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [3, 4, 5]
    );
    assert!(skipped[1]["Error"].as_str().unwrap().contains("utf-8"));
}

#[test]
fn stdin_emits_an_event_before_eof() {
    let mut child = inspect()
        .args(["--session-log", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let (sender, receiver) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in stdout.lines() {
            if sender.send(line).is_err() {
                break;
            }
        }
    });

    stdin.write_all(b"{\"type\":\"user\"}\n").unwrap();
    let first = receiver.recv_timeout(Duration::from_secs(5));
    if first.is_err() {
        let _ = child.kill();
    }
    drop(stdin);
    let status = child.wait().unwrap();
    reader.join().unwrap();

    let event: Value = serde_json::from_str(&first.unwrap().unwrap()).unwrap();
    assert_eq!(event["LineNumber"], 1);
    let summary: Value = serde_json::from_str(&receiver.try_recv().unwrap().unwrap()).unwrap();
    assert_eq!(summary["ParsedLines"], 1);
    assert!(status.success());
}

#[test]
fn summary_only_preserves_counts_and_exit_status() {
    let input = b"\n{}\ninvalid\n";
    let default = records(&run_stdin(input, "-", &[]), 0);
    let summary = records(&run_stdin(input, "-", &["--summary-only"]), 0);
    assert_eq!(summary, default[1..]);

    let malformed = run_stdin(b"invalid\n{\"unfinished\":", "-", &["--summary-only"]);
    let summary = records(&malformed, 254);
    assert_eq!(summary.len(), 1);
    assert_eq!(summary[0]["ParsedLines"], 0);
    assert_eq!(summary[0]["SkippedLines"].as_array().unwrap().len(), 2);
    assert!(
        String::from_utf8(malformed.stderr)
            .unwrap()
            .contains("none of its 2 non-empty lines is a JSON object")
    );
    let summary = records(&run_stdin(b"\n", "-", &["--summary-only"]), 0);
    assert_eq!(
        summary,
        [
            json!({"Record": "summary", "SchemaVersion": 1, "ParsedLines": 0, "SkippedCount": 0, "SkippedLines": []})
        ]
    );
}

#[test]
fn debug_reports_skips_without_echoing_inline_input() {
    let input = "{\"content\":\"synthetic secret marker\"}\ninvalid";
    let output = inspect()
        .args(["--session-log", input, "--debug"])
        .output()
        .unwrap();
    let events = records(&output, 0);
    assert_eq!(events[1]["SkippedLines"][0]["LineNumber"], 2);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("debug: skipped line 2:"));
    assert!(!stderr.contains("synthetic secret marker"));
}

#[test]
fn human_formats_escape_control_characters() {
    let line = r#"{"type":"tab\tline\nreturn\rgo\u202e\u2066\u2028\u2029\ufeff","usage":{"wide\n語":"on\u0007off"}}"#;
    for format in ["text", "table"] {
        let output = run_stdin(line.as_bytes(), "-", &["--output", format]);
        assert!(output.status.success());
        let output = String::from_utf8(output.stdout).unwrap();
        assert!(output.contains("return\\rgo\\u{202e}\\u{2066}\\u{2028}\\u{2029}\\u{feff}"));
        assert!(!output.contains('\r'));
        assert!(!output.contains('\u{7}'));
        assert!(!output.contains('\u{202e}'));
        assert!(!output.contains('\u{2066}'));
        assert!(!output.contains('\u{2028}'));
        assert!(!output.contains('\u{2029}'));
        assert!(!output.contains('\u{feff}'));
        if format == "text" {
            assert!(
                output.contains(
                    "tab\\tline\\nreturn\\rgo\\u{202e}\\u{2066}\\u{2028}\\u{2029}\\u{feff}"
                )
            );
        } else {
            assert!(output.contains("wide\\n語"));
        }
    }
    let output = run_stdin(line.as_bytes(), "-", &[]);
    assert_eq!(
        records(&output, 0)[0]["EventType"],
        "tab\tline\nreturn\rgo\u{202e}\u{2066}\u{2028}\u{2029}\u{feff}"
    );
}

#[test]
fn cli_exit_codes_distinguish_help_parameters_and_unusable_input() {
    for help_args in [
        &["help"][..],
        &["session", "help"][..],
        &["session", "inspect-session", "help"][..],
    ] {
        let output = binary().args(help_args).output().unwrap();
        assert!(output.status.success(), "args: {help_args:?}");
    }
    let output = inspect().arg("help").output().unwrap();
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("--summary-only"));
    assert!(help.contains("--session-log"));

    let output = inspect().args(["help", "extra"]).output().unwrap();
    assert_eq!(output.status.code(), Some(252));

    let large_stdin_early_exit = run_stdin(&vec![b'{'; 128 * 1024], "-", &["--unknown"]);
    assert_eq!(large_stdin_early_exit.status.code(), Some(252));

    let secret_file = format!("file://{}/Cargo.toml", env!("CARGO_MANIFEST_DIR"));
    let output_eq = format!("--output={secret_file}");
    for rejected in [
        &["--session-log", "{}", &secret_file][..],
        &["--session-log", "{}", "--", &secret_file][..],
        &["--session-log", "{}", "--output", &secret_file][..],
        &["--session-log", "{}", &output_eq][..],
    ] {
        let output = inspect().args(rejected).output().unwrap();
        assert_eq!(output.status.code(), Some(252), "args: {rejected:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("[package]"),
            "leaked file content for {rejected:?}: {stderr}"
        );
    }

    let output = binary().arg("--version").output().unwrap();
    assert!(output.status.success());
    let output = inspect().arg("--unknown").output().unwrap();
    assert_eq!(output.status.code(), Some(252));
    let output = inspect()
        .args(["--session-log", "file://."])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(252));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("directory")
    );
    let output = inspect()
        .args(["--session-log", "file://./missing-synthetic-file"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(252));
    let output = inspect().args(["--session-log", "help"]).output().unwrap();
    assert_eq!(records(&output, 254)[0]["SkippedLines"][0]["LineNumber"], 1);
    assert!(!String::from_utf8_lossy(&output.stderr).contains("did you mean file://"));

    let output = inspect()
        .args(["--session-log", "Cargo.toml"])
        .output()
        .unwrap();
    assert_eq!(records(&output, 254)[0]["SkippedLines"][0]["LineNumber"], 1);
    assert!(String::from_utf8_lossy(&output.stderr).contains("(did you mean file://Cargo.toml?)"));
}

#[test]
fn a_closed_output_pipe_exits_quietly() {
    let mut child = inspect()
        .args(["--session-log", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    child.stdin.take().unwrap().write_all(b"{}\n").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
}

#[test]
fn claude_sample_fixture_matches_expected_normalized_events() {
    let fixture = format!(
        "file://{}/tests/fixtures/claude-sample.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    let output = inspect()
        .args(["--session-log", &fixture])
        .output()
        .unwrap();
    let events = records(&output, 0);

    let write_input =
        r#"{"file_path":"/workspace/src/lib.rs","content":"pub mod session;\n"}"#.len();
    let edit_input = r#"{"file_path":"src/lib.rs","old_string":"a","new_string":"b"}"#.len();
    assert_eq!(
        events,
        vec![
            json!({
                "Record": "event",
                "LineNumber": 1,
                "Timestamp": "2026-03-01T10:00:00Z",
                "Dialect": "claude",
                "EventType": "user",
                "ToolName": null, "ToolNames": [],
                "Usage": {},
                "Payload": {"Kind": "text", "Kinds": ["text"], "Chars": 33}
            }),
            json!({
                "Record": "event",
                "LineNumber": 2,
                "Timestamp": "2026-03-01T10:00:02Z",
                "Dialect": "claude",
                "EventType": "assistant",
                "ToolName": "Write", "ToolNames": ["Write"],
                "Usage": {
                    "input_tokens": 120,
                    "output_tokens": 38,
                    "cache_read_input_tokens": 640
                },
                "Payload": {"Kind": "thinking", "Kinds": ["thinking", "redacted_thinking", "tool_use"], "Chars": 26 + write_input}
            }),
            json!({
                "Record": "event",
                "LineNumber": 3,
                "Timestamp": "2026-03-01T10:00:03Z",
                "Dialect": "claude",
                "EventType": "user",
                "ToolName": "Write", "ToolNames": ["Write"],
                "Usage": {},
                "Payload": {"Kind": "tool_result", "Kinds": ["tool_result"], "Chars": 14}
            }),
            json!({
                "Record": "event",
                "LineNumber": 4,
                "Timestamp": "2026-03-01T10:00:05Z",
                "Dialect": "claude",
                "EventType": "assistant",
                "ToolName": "Edit", "ToolNames": ["Edit"],
                "Usage": {"input_tokens": 140, "output_tokens": 22},
                "Payload": {"Kind": "tool_use", "Kinds": ["tool_use", "text"], "Chars": edit_input + 8}
            }),
            json!({
                "Record": "summary", "SchemaVersion": 1, "ParsedLines": 4, "SkippedCount": 0, "SkippedLines": []
            }),
        ]
    );
}

#[test]
fn codex_sample_fixture_matches_expected_normalized_events() {
    let fixture = format!(
        "file://{}/tests/fixtures/codex-sample.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    let output = inspect()
        .args(["--session-log", &fixture])
        .output()
        .unwrap();
    let events = records(&output, 0);

    let meta_chars = r#"{"id":"sess-demo-1","cwd":"/workspace"}"#.len();
    let shell_chars = r#"{"type":"exec","command":["cargo","test"]}"#.len();
    let web_chars = r#"{"type":"search","query":"rfc 8259"}"#.len();
    let mcp_chars = r#"{"topic":"serde"}"#.len();
    let token1_chars = r#"{"type":"token_count","info":{"total_token_usage":{"input_tokens":500,"output_tokens":90},"last_token_usage":{"input_tokens":210,"output_tokens":45}}}"#.len();
    let token2_chars = r#"{"type":"token_count","info":{"total_token_usage":{"input_tokens":500},"last_token_usage":null}}"#.len();

    assert_eq!(
        events,
        vec![
            json!({
                "Record": "event",
                "LineNumber": 1,
                "Timestamp": "2026-03-02T08:00:00Z",
                "Dialect": "codex",
                "EventType": "session_meta",
                "ToolName": null, "ToolNames": [],
                "Usage": {},
                "Payload": {"Kind": "object", "Kinds": ["object"], "Chars": meta_chars}
            }),
            json!({
                "Record": "event",
                "LineNumber": 2,
                "Timestamp": "2026-03-02T08:00:01Z",
                "Dialect": "codex",
                "EventType": "response_item",
                "ToolName": null, "ToolNames": [],
                "Usage": {},
                "Payload": {"Kind": "reasoning", "Kinds": ["reasoning"], "Chars": 13}
            }),
            json!({
                "Record": "event",
                "LineNumber": 3,
                "Timestamp": "2026-03-02T08:00:02Z",
                "Dialect": "codex",
                "EventType": "response_item",
                "ToolName": "read_file", "ToolNames": ["read_file"],
                "Usage": {},
                "Payload": {"Kind": "function_call", "Kinds": ["function_call"], "Chars": 21}
            }),
            json!({
                "Record": "event",
                "LineNumber": 4,
                "Timestamp": "2026-03-02T08:00:03Z",
                "Dialect": "codex",
                "EventType": "response_item",
                "ToolName": "read_file", "ToolNames": ["read_file"],
                "Usage": {},
                "Payload": {"Kind": "function_call_output", "Kinds": ["function_call_output"], "Chars": 23}
            }),
            json!({
                "Record": "event",
                "LineNumber": 5,
                "Timestamp": "2026-03-02T08:00:04Z",
                "Dialect": "codex",
                "EventType": "response_item",
                "ToolName": "apply_patch", "ToolNames": ["apply_patch"],
                "Usage": {},
                "Payload": {"Kind": "custom_tool_call", "Kinds": ["custom_tool_call"], "Chars": 15}
            }),
            json!({
                "Record": "event",
                "LineNumber": 6,
                "Timestamp": "2026-03-02T08:00:05Z",
                "Dialect": "codex",
                "EventType": "response_item",
                "ToolName": "apply_patch", "ToolNames": ["apply_patch"],
                "Usage": {},
                "Payload": {"Kind": "custom_tool_call_output", "Kinds": ["custom_tool_call_output"], "Chars": 5}
            }),
            json!({
                "Record": "event",
                "LineNumber": 7,
                "Timestamp": "2026-03-02T08:00:06Z",
                "Dialect": "codex",
                "EventType": "response_item",
                "ToolName": "local_shell", "ToolNames": ["local_shell"],
                "Usage": {},
                "Payload": {"Kind": "local_shell_call", "Kinds": ["local_shell_call"], "Chars": shell_chars}
            }),
            json!({
                "Record": "event",
                "LineNumber": 8,
                "Timestamp": "2026-03-02T08:00:07Z",
                "Dialect": "codex",
                "EventType": "response_item",
                "ToolName": "local_shell", "ToolNames": ["local_shell"],
                "Usage": {},
                "Payload": {"Kind": "local_shell_call_output", "Kinds": ["local_shell_call_output"], "Chars": 2}
            }),
            json!({
                "Record": "event",
                "LineNumber": 9,
                "Timestamp": "2026-03-02T08:00:08Z",
                "Dialect": "codex",
                "EventType": "response_item",
                "ToolName": "web_search", "ToolNames": ["web_search"],
                "Usage": {},
                "Payload": {"Kind": "web_search_call", "Kinds": ["web_search_call"], "Chars": web_chars}
            }),
            json!({
                "Record": "event",
                "LineNumber": 10,
                "Timestamp": "2026-03-02T08:00:09Z",
                "Dialect": "codex",
                "EventType": "response_item",
                "ToolName": "docs_lookup", "ToolNames": ["docs_lookup"],
                "Usage": {},
                "Payload": {"Kind": "mcp_tool_call", "Kinds": ["mcp_tool_call"], "Chars": mcp_chars}
            }),
            json!({
                "Record": "event",
                "LineNumber": 11,
                "Timestamp": "2026-03-02T08:00:10Z",
                "Dialect": "codex",
                "EventType": "response_item",
                "ToolName": "docs_lookup", "ToolNames": ["docs_lookup"],
                "Usage": {},
                "Payload": {"Kind": "mcp_tool_call_output", "Kinds": ["mcp_tool_call_output"], "Chars": 7}
            }),
            json!({
                "Record": "event",
                "LineNumber": 12,
                "Timestamp": "2026-03-02T08:00:11Z",
                "Dialect": "codex",
                "EventType": "event_msg",
                "ToolName": null, "ToolNames": [],
                "Usage": {"input_tokens": 210, "output_tokens": 45},
                "Payload": {"Kind": "token_count", "Kinds": ["token_count"], "Chars": token1_chars}
            }),
            json!({
                "Record": "event",
                "LineNumber": 13,
                "Timestamp": "2026-03-02T08:00:12Z",
                "Dialect": "codex",
                "EventType": "event_msg",
                "ToolName": null, "ToolNames": [],
                "Usage": {},
                "Payload": {"Kind": "token_count", "Kinds": ["token_count"], "Chars": token2_chars}
            }),
            json!({
                "Record": "summary", "SchemaVersion": 1, "ParsedLines": 13, "SkippedCount": 0, "SkippedLines": []
            }),
        ]
    );
}

fn fixture(name: &str) -> String {
    format!(
        "file://{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn session(args: &[&str]) -> Output {
    binary().arg("session").args(args).output().unwrap()
}

#[test]
fn non_object_lines_are_skipped_and_numeric_timestamps_pass_through() {
    let output = run_stdin(b"1\n\"x\"\n[{}]\nnull\n", "-", &[]);
    let summary = &records(&output, 254)[0];
    assert_eq!(summary["ParsedLines"], 0);
    assert_eq!(summary["SkippedCount"], 4);
    assert_eq!(summary["SkippedLines"][3]["Error"], "not a JSON object");

    let input = b"{\"timestamp\":1700000000}\n{\"timestamp\":true,\"created_at\":\"later\"}\n";
    let events = records(&run_stdin(input, "-", &[]), 0);
    assert_eq!(events[0]["Timestamp"], json!(1_700_000_000));
    assert_eq!(events[1]["Timestamp"], "later");
}

#[test]
fn strict_changes_only_the_exit_code_and_boolean_flags_can_be_negated() {
    let input = b"{\"type\":\"user\"}\ninvalid\n";
    let lenient = records(&run_stdin(input, "-", &[]), 0);
    let strict = run_stdin(input, "-", &["--strict"]);
    assert_eq!(records(&strict, 254), lenient);
    assert!(String::from_utf8_lossy(&strict.stderr).contains("1 skipped line"));
    records(&run_stdin(b"{}\n", "-", &["--strict"]), 0);

    let negated = run_stdin(input, "-", &["--strict", "--no-strict"]);
    assert_eq!(records(&negated, 0), lenient);
    let negated = run_stdin(input, "-", &["--summary-only", "--no-summary-only"]);
    assert_eq!(records(&negated, 0), lenient);
    let restored = run_stdin(input, "-", &["--no-summary-only", "--summary-only"]);
    assert_eq!(records(&restored, 0), lenient[1..]);

    let output = binary()
        .args(["--debug", "session", "inspect-session", "--no-debug"])
        .args(["--session-log", "{}\ninvalid"])
        .output()
        .unwrap();
    records(&output, 0);
    assert!(output.stderr.is_empty());
    let output = binary()
        .args(["--no-debug", "session", "inspect-session", "--debug"])
        .args(["--session-log", "{}\ninvalid"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains("debug: skipped line 2:"));
}

#[test]
fn line_limit_is_validated_and_applied() {
    let input = b"{\"type\":\"user\"}\n{}\n";
    let events = records(&run_stdin(input, "-", &["--max-line-bytes", "4"]), 0);
    assert_eq!(events[0]["LineNumber"], 2);
    assert_eq!(
        events[1]["SkippedLines"],
        json!([{"LineNumber": 1, "Error": "line exceeds 4 bytes"}])
    );
    for invalid in ["0", "-1", "many"] {
        let output = run_stdin(input, "-", &[&format!("--max-line-bytes={invalid}")]);
        assert_eq!(output.status.code(), Some(252), "{invalid}");
    }
}

#[test]
fn text_output_has_one_line_per_record_with_fixed_columns() {
    let output = session(&[
        "inspect-session",
        "--session-log",
        &fixture("codex-sample.jsonl"),
        "--output",
        "text",
    ]);
    let text = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 14);
    assert!(
        lines[..13]
            .iter()
            .all(|line| line.split('\t').count() == 11)
    );
    assert_eq!(
        lines[2],
        "event\t3\t2026-03-02T08:00:02Z\tcodex\tresponse_item\tread_file\tread_file\tNone\tfunction_call\tfunction_call\t21"
    );
    assert_eq!(lines[13], "summary\t1\t13\t0\tNone");
}

#[test]
fn table_output_titles_the_summary_and_omits_empty_usage() {
    let output = run_stdin(b"{\"type\":\"user\"}\n", "-", &["--output", "table"]);
    let table = String::from_utf8(output.stdout).unwrap();
    assert_eq!(table.matches("InspectSession").count(), 1);
    assert_eq!(table.matches(" Summary ").count(), 1);
    assert!(!table.contains("Usage"), "{table}");
}

#[test]
fn summarize_session_counts_each_request_usage_once() {
    let output = session(&[
        "summarize-session",
        "--session-log",
        &fixture("claude-sample.jsonl"),
    ]);
    let report = records(&output, 0);
    assert_eq!(
        report[0],
        json!({
            "Record": "session",
            "FirstTimestamp": "2026-03-01T10:00:00Z",
            "LastTimestamp": "2026-03-01T10:00:05Z",
            "DurationMs": 5000,
            "PayloadChars": 209,
            "Dialects": {"claude": 4},
            "EventTypes": {"user": 2, "assistant": 2},
            "Tools": [
                {"ToolName": "Write", "CallCount": 1, "ResultCount": 1},
                {"ToolName": "Edit", "CallCount": 1, "ResultCount": 0}
            ],
            "UsageTotals": {
                "input_tokens": 260,
                "output_tokens": 60,
                "cache_read_input_tokens": 640
            }
        })
    );
    assert_eq!(report[1]["ParsedLines"], 4);

    let input = concat!(
        r#"{"message":{"id":"msg-1","usage":{"output_tokens":3}}}"#,
        "\n",
        r#"{"message":{"id":"msg-1","usage":{"output_tokens":8}}}"#,
        "\n",
        r#"{"payload":{"type":"token_count","info":{"total_token_usage":{"output_tokens":5},"last_token_usage":{"output_tokens":5}}}}"#,
        "\n",
        r#"{"payload":{"type":"token_count","info":{"total_token_usage":{"output_tokens":5},"last_token_usage":{"output_tokens":5}}}}"#,
    );
    let report = records(&session(&["summarize-session", "--session-log", input]), 0);
    assert_eq!(report[0]["UsageTotals"], json!({"output_tokens": 13}));
    assert_eq!(report[0]["DurationMs"], Value::Null);
}

#[test]
fn list_top_commands_rank_by_usage_and_payload_size() {
    let input = concat!(
        r#"{"type":"assistant","message":{"id":"a","content":"four","usage":{"output_tokens":5}}}"#,
        "\n",
        r#"{"type":"assistant","message":{"id":"b","content":"longest","usage":{"output_tokens":9}}}"#,
        "\n",
        r#"{"type":"assistant","message":{"id":"b","content":"same","usage":{"output_tokens":9}}}"#,
        "\n",
        r#"{"type":"user","message":{"content":"none"}}"#,
        "\n",
        r#"{"type":"assistant","message":{"id":"c","content":"x","usage":{"output_tokens":5,"input_tokens":1}}}"#,
    );
    let ranks = |args: &[&str]| -> Vec<(u64, u64)> {
        let output = session(&[args, &["--session-log", input]].concat());
        let mut ranked = records(&output, 0);
        let summary = ranked.pop().unwrap();
        assert_eq!(summary["Record"], "summary");
        assert_eq!(summary["ParsedLines"], 5);
        ranked
            .iter()
            .map(|r| {
                (
                    r["Rank"].as_u64().unwrap(),
                    r["LineNumber"].as_u64().unwrap(),
                )
            })
            .collect()
    };
    assert_eq!(ranks(&["list-top-events"]), [(1, 2), (2, 1), (3, 5)]);
    assert_eq!(
        ranks(&["list-top-events", "--max-items", "2"]),
        [(1, 2), (2, 1)]
    );
    assert_eq!(
        ranks(&["list-top-events", "--usage-key", "input_tokens"]),
        [(1, 5)]
    );
    assert_eq!(
        ranks(&["list-top-payloads", "--max-items=3"]),
        [(1, 2), (2, 1), (3, 3)]
    );
    let invalid = session(&[
        "list-top-events",
        "--session-log",
        input,
        "--max-items",
        "0",
    ]);
    assert_eq!(invalid.status.code(), Some(252));
}

#[test]
fn get_timeline_reports_elapsed_and_delta_milliseconds() {
    let input = concat!(
        "{\"type\":\"summary\"}\n",
        "{\"timestamp\":\"2026-03-01T10:00:00Z\"}\n",
        "{\"timestamp\":\"unparseable\"}\n",
        "{\"timestamp\":\"2026-03-01T10:00:02.500Z\"}\n",
        "{\"timestamp\":\"2026-03-01T10:00:01Z\"}\n",
    );
    let entries = records(&session(&["get-timeline", "--session-log", input]), 0);
    let times: Vec<Value> = entries[..5]
        .iter()
        .map(|entry| json!([entry["ElapsedMs"], entry["DeltaMs"]]))
        .collect();
    assert_eq!(
        times,
        [
            json!([null, null]),
            json!([0, null]),
            json!([null, null]),
            json!([2500, 2500]),
            json!([1000, -1500])
        ]
    );
    assert_eq!(entries[0]["Record"], "timeline");
    assert_eq!(entries[5]["Record"], "summary");
}

#[test]
fn merge_sessions_orders_events_by_time_and_labels_each_source() {
    let claude = fixture("claude-sample.jsonl");
    let inline = concat!(
        "{\"timestamp\":\"2026-03-01T10:00:01Z\"}\n",
        "invalid\n",
        "{\"timestamp\":\"2026-03-01T19:00:04+09:00\"}"
    );
    let args = ["merge-sessions", "--session-logs", &claude, inline];
    let merged = records(&session(&args), 0);
    let order: Vec<(&str, u64)> = merged[..6]
        .iter()
        .map(|event| {
            (
                event["Source"].as_str().unwrap(),
                event["LineNumber"].as_u64().unwrap(),
            )
        })
        .collect();
    let claude_label = claude.as_str();
    assert_eq!(
        order,
        [
            (claude_label, 1),
            ("inline-2", 1),
            (claude_label, 2),
            (claude_label, 3),
            ("inline-2", 3),
            (claude_label, 4),
        ]
    );
    assert_eq!(merged[6]["Source"], claude_label);
    assert_eq!(merged[7]["Source"], "inline-2");
    assert_eq!(merged[7]["SkippedCount"], 1);

    let unusable = session(&["merge-sessions", "--session-logs", &claude, "invalid"]);
    assert_eq!(records(&unusable, 254).len(), 6);
    assert!(String::from_utf8_lossy(&unusable.stderr).contains("--session-logs inline-2"));
    let twice = session(&["merge-sessions", "--session-logs", "-", "file:///dev/stdin"]);
    assert_eq!(twice.status.code(), Some(252));
}

#[test]
fn redact_hides_names_strings_and_paths_consistently() {
    let input = concat!(
        r#"{"type":"assistant","message":{"usage":{"output_tokens":4,"tier":"private-tier"},"content":[{"type":"tool_use","id":"1","name":"mcp__private__read","input":{}},{"type":"tool_use","id":"2","name":"mcp__private__write","input":{}}]}}"#,
        "\n",
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"2","content":"ok"}]}}"#,
    );
    let temp = TempFile::new("private-path");
    fs::write(temp.path(), input).unwrap();
    let source = format!("file://{}", temp.path().display());
    for args in [
        &["inspect-session", "--session-log", &source][..],
        &["summarize-session", "--session-log", &source],
        &["list-top-events", "--session-log", &source],
        &["get-timeline", "--session-log", &source],
        &["list-top-payloads", "--session-log", &source],
        &["merge-sessions", "--session-logs", &source],
    ] {
        let visible = session(args);
        assert!(
            String::from_utf8_lossy(&visible.stdout).contains("private"),
            "{args:?}"
        );
        let redacted = session(&[args, &["--redact"]].concat());
        records(&redacted, 0);
        assert!(
            !String::from_utf8_lossy(&redacted.stdout).contains("private"),
            "{args:?}"
        );
    }
    let events = records(&run_stdin(input.as_bytes(), "-", &["--redact"]), 0);
    assert_eq!(events[0]["ToolNames"], json!(["tool-1", "tool-2"]));
    assert_eq!(events[1]["ToolName"], "tool-2");
    assert_eq!(
        events[0]["Usage"],
        json!({"output_tokens": 4, "tier": "[REDACTED]"})
    );
}

#[test]
fn normalized_and_profile_share_timings_and_honor_processing_options() {
    let log = r#"{"sessionId":"private-session","type":"assistant","timestamp":"2026-01-01T00:00:00Z","message":{"content":[{"type":"tool_use","id":"private-id","name":"private-name"}]}}
bad
{"type":"user","timestamp":"2026-01-01T00:00:00.250Z","message":{"content":[{"type":"tool_result","tool_use_id":"private-id"}]}}"#;
    for (command, kind, calls) in [
        ("normalize", "normalized", "ToolCalls"),
        ("profile", "profile", "LongestCalls"),
    ] {
        let output = binary()
            .args([
                "session",
                command,
                "--session-log",
                log,
                "--strict",
                "--redact",
            ])
            .output()
            .unwrap();
        let rows = records(&output, 254);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["Record"], kind);
        assert_eq!(rows[0]["SchemaVersion"], 1);
        assert_eq!(rows[0]["Session"]["Timing"]["ToolWaitMs"], 250);
        assert_eq!(
            rows[0][calls][0],
            json!({
                "Turn":1,"CallId":null,"ToolName":"tool-1","CallLine":1,"ResultLine":3,
                "StartMs":1767225600000i64,"EndMs":1767225600250i64,"DurationMs":250
            })
        );
        assert!(!rows[0].to_string().contains("private"));
        assert_eq!(rows[1]["Record"], "summary");
        assert_eq!(rows[1]["SkippedCount"], 1);
    }
}

#[test]
fn token_totals_beyond_u64_saturate_in_every_format() {
    let line = r#"{"type":"assistant","message":{"usage":{"input_tokens":18446744073709551615}}}"#;
    let log = format!("{line}\n{line}");
    for command in ["normalize", "profile"] {
        for format in ["json", "text", "table"] {
            let output = session(&[command, "--session-log", &log, "--output", format]);
            assert_eq!(output.status.code(), Some(0), "{command} {format}");
            if format == "json" {
                let report = &records(&output, 0)[0];
                for usage in [&report["Session"]["Usage"], &report["Turns"][0]["Usage"]] {
                    assert_eq!(usage["input_tokens"], u64::MAX);
                }
            }
        }
    }
}
