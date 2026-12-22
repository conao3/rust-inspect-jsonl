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
            "LineNumber": 1,
            "Timestamp": "2026-02-27T09:36:33Z",
            "EventType": "assistant",
            "ToolName": "Read",
            "Usage": {"output_tokens": 45},
            "Payload": {"Kind": "tool_use", "Chars": 5}
        })
    );
    assert_eq!(events[1]["ToolName"], "Write");
    assert_eq!(events[2]["ToolName"], "Read");
    assert_eq!(events[3]["ToolName"], Value::Null);
    assert_eq!(events[4], json!({"ParsedLines": 4, "SkippedLines": []}));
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
        json!({"Kind": "function_call", "Chars": 2})
    );
    assert_eq!(
        events[1]["Payload"],
        json!({"Kind": "custom_tool_call", "Chars": 2})
    );
    assert_eq!(events[2]["ToolName"], Value::Null);
    assert_eq!(events[3]["ToolName"], "echo");
    assert_eq!(events[4]["ToolName"], "search");
    assert_eq!(
        events[4]["Payload"],
        json!({"Kind": "function_call_output", "Chars": 3})
    );
    assert_eq!(
        events[5]["Payload"],
        json!({"Kind": "input_text", "Chars": 2})
    );
    assert_eq!(events[6]["Usage"], json!({"input_tokens": u64::MAX}));
    assert_eq!(events[7]["Usage"], json!({}));
    assert_eq!(events[8], json!({"ParsedLines": 8, "SkippedLines": []}));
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
        json!({"Kind": "text", "Chars": 100_000})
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
            .contains("none of its 2 non-empty lines is JSON")
    );
    let summary = records(&run_stdin(b"\n", "-", &["--summary-only"]), 0);
    assert_eq!(summary, [json!({"ParsedLines": 0, "SkippedLines": []})]);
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
                "LineNumber": 1,
                "Timestamp": "2026-03-01T10:00:00Z",
                "EventType": "user",
                "ToolName": null,
                "Usage": {},
                "Payload": {"Kind": "text", "Chars": 33}
            }),
            json!({
                "LineNumber": 2,
                "Timestamp": "2026-03-01T10:00:02Z",
                "EventType": "assistant",
                "ToolName": "Write",
                "Usage": {
                    "input_tokens": 120,
                    "output_tokens": 38,
                    "cache_read_input_tokens": 640
                },
                "Payload": {"Kind": "thinking", "Chars": 26 + write_input}
            }),
            json!({
                "LineNumber": 3,
                "Timestamp": "2026-03-01T10:00:03Z",
                "EventType": "user",
                "ToolName": "Write",
                "Usage": {},
                "Payload": {"Kind": "tool_result", "Chars": 14}
            }),
            json!({
                "LineNumber": 4,
                "Timestamp": "2026-03-01T10:00:05Z",
                "EventType": "assistant",
                "ToolName": "Edit",
                "Usage": {"input_tokens": 140, "output_tokens": 22},
                "Payload": {"Kind": "tool_use", "Chars": edit_input + 8}
            }),
            json!({
                "ParsedLines": 4,
                "SkippedLines": []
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
                "LineNumber": 1,
                "Timestamp": "2026-03-02T08:00:00Z",
                "EventType": "session_meta",
                "ToolName": null,
                "Usage": {},
                "Payload": {"Kind": "object", "Chars": meta_chars}
            }),
            json!({
                "LineNumber": 2,
                "Timestamp": "2026-03-02T08:00:01Z",
                "EventType": "response_item",
                "ToolName": null,
                "Usage": {},
                "Payload": {"Kind": "reasoning", "Chars": 13}
            }),
            json!({
                "LineNumber": 3,
                "Timestamp": "2026-03-02T08:00:02Z",
                "EventType": "response_item",
                "ToolName": "read_file",
                "Usage": {},
                "Payload": {"Kind": "function_call", "Chars": 21}
            }),
            json!({
                "LineNumber": 4,
                "Timestamp": "2026-03-02T08:00:03Z",
                "EventType": "response_item",
                "ToolName": "read_file",
                "Usage": {},
                "Payload": {"Kind": "function_call_output", "Chars": 23}
            }),
            json!({
                "LineNumber": 5,
                "Timestamp": "2026-03-02T08:00:04Z",
                "EventType": "response_item",
                "ToolName": "apply_patch",
                "Usage": {},
                "Payload": {"Kind": "custom_tool_call", "Chars": 15}
            }),
            json!({
                "LineNumber": 6,
                "Timestamp": "2026-03-02T08:00:05Z",
                "EventType": "response_item",
                "ToolName": "apply_patch",
                "Usage": {},
                "Payload": {"Kind": "custom_tool_call_output", "Chars": 5}
            }),
            json!({
                "LineNumber": 7,
                "Timestamp": "2026-03-02T08:00:06Z",
                "EventType": "response_item",
                "ToolName": "local_shell",
                "Usage": {},
                "Payload": {"Kind": "local_shell_call", "Chars": shell_chars}
            }),
            json!({
                "LineNumber": 8,
                "Timestamp": "2026-03-02T08:00:07Z",
                "EventType": "response_item",
                "ToolName": "local_shell",
                "Usage": {},
                "Payload": {"Kind": "local_shell_call_output", "Chars": 2}
            }),
            json!({
                "LineNumber": 9,
                "Timestamp": "2026-03-02T08:00:08Z",
                "EventType": "response_item",
                "ToolName": "web_search",
                "Usage": {},
                "Payload": {"Kind": "web_search_call", "Chars": web_chars}
            }),
            json!({
                "LineNumber": 10,
                "Timestamp": "2026-03-02T08:00:09Z",
                "EventType": "response_item",
                "ToolName": "docs_lookup",
                "Usage": {},
                "Payload": {"Kind": "mcp_tool_call", "Chars": mcp_chars}
            }),
            json!({
                "LineNumber": 11,
                "Timestamp": "2026-03-02T08:00:10Z",
                "EventType": "response_item",
                "ToolName": "docs_lookup",
                "Usage": {},
                "Payload": {"Kind": "mcp_tool_call_output", "Chars": 7}
            }),
            json!({
                "LineNumber": 12,
                "Timestamp": "2026-03-02T08:00:11Z",
                "EventType": "event_msg",
                "ToolName": null,
                "Usage": {"input_tokens": 210, "output_tokens": 45},
                "Payload": {"Kind": "token_count", "Chars": token1_chars}
            }),
            json!({
                "LineNumber": 13,
                "Timestamp": "2026-03-02T08:00:12Z",
                "EventType": "event_msg",
                "ToolName": null,
                "Usage": {},
                "Payload": {"Kind": "token_count", "Chars": token2_chars}
            }),
            json!({
                "ParsedLines": 13,
                "SkippedLines": []
            }),
        ]
    );
}
