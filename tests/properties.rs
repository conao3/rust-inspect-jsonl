use rust_inspect_jsonl::error::Error;
use rust_inspect_jsonl::output::{self, OutputFormat};
use rust_inspect_jsonl::session::{self, Event};
use serde_json::{Map, Value, json};
use std::io::{self, BufRead, Cursor, Read};
use unicode_width::UnicodeWidthStr;

struct FailingReader {
    prefix: Cursor<Vec<u8>>,
    failed: bool,
}

impl FailingReader {
    fn new(prefix: &[u8]) -> Self {
        Self {
            prefix: Cursor::new(prefix.to_vec()),
            failed: false,
        }
    }
}

impl Read for FailingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.prefix.read(buf)?;
        if count > 0 {
            return Ok(count);
        }
        self.failed = true;
        Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "simulated disk failure",
        ))
    }
}

impl BufRead for FailingReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let slice = self.prefix.fill_buf()?;
        if !slice.is_empty() {
            return Ok(slice);
        }
        self.failed = true;
        Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "simulated disk failure",
        ))
    }

    fn consume(&mut self, amt: usize) {
        self.prefix.consume(amt);
    }
}

#[test]
fn mid_stream_io_error_returns_target_exit_254() {
    let reader = FailingReader::new(b"{\"type\":\"user\"}\n");
    let mut emitted = 0;
    let err = session::inspect(
        reader,
        Some(|_: Event<'_>| {
            emitted += 1;
            Ok(())
        }),
        false,
    )
    .unwrap_err();
    assert_eq!(emitted, 1);
    assert!(matches!(err, Error::Target(_)));
    assert_eq!(err.exit_code(), 254);
    assert!(err.message().contains("simulated disk failure"));
}

#[test]
fn concatenated_json_empty_ids_and_direct_tool_name_behave_deterministically() {
    let input = concat!(
        r#"{"a":1}{"b":2}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"","name":"Read","input":{}}]}}"#,
        "\n",
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"","content":"ignored"}]}}"#,
        "\n",
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"missing","tool_name":"Bash","content":"ok"}]}}"#,
        "\n",
        r#"{"type":"custom_event","tool_name":"DirectTool","content":"payload"}"#,
        "\n",
    );
    let mut events = Vec::new();
    let summary = session::inspect(
        Cursor::new(input.as_bytes()),
        Some(|event: Event<'_>| {
            events.push(serde_json::to_value(&event).unwrap());
            Ok(())
        }),
        false,
    )
    .unwrap();

    assert_eq!(summary.parsed_lines, 4);
    assert_eq!(summary.skipped_lines.len(), 1);
    assert_eq!(summary.skipped_lines[0].line_number, 1);

    assert_eq!(events[0]["LineNumber"], 2);
    assert_eq!(events[0]["ToolName"], "Read");
    assert_eq!(events[1]["LineNumber"], 3);
    assert_eq!(events[1]["ToolName"], Value::Null);
    assert_eq!(events[2]["LineNumber"], 4);
    assert_eq!(events[2]["ToolName"], "Bash");
    assert_eq!(events[3]["LineNumber"], 5);
    assert_eq!(events[3]["ToolName"], "DirectTool");
}

#[test]
fn text_and_table_formats_render_exact_expected_layouts() {
    let record = json!({
        "LineNumber": 1,
        "EventType": "assistant",
        "Lines": ["first", ""],
        "Payload": {"Kind": "text", "Chars": 5}
    });

    let rendered_text =
        output::render_line("InspectSession", record.clone(), OutputFormat::Text).unwrap();
    assert_eq!(
        rendered_text,
        "1\tassistant\nLINES\tfirst\t\nPAYLOAD\ttext\t5\n"
    );

    let rendered_table =
        output::render_line("InspectSession", record, OutputFormat::Table).unwrap();
    let expected_table = concat!(
        "--------------------------\n",
        "|     InspectSession     |\n",
        "+------------+-----------+\n",
        "| LineNumber | 1         |\n",
        "| EventType  | assistant |\n",
        "| Lines      | first     |\n",
        "|            |           |\n",
        "+------------+-----------+\n",
        "----------------\n",
        "|   Payload    |\n",
        "+-------+------+\n",
        "| Kind  | text |\n",
        "| Chars | 5    |\n",
        "+-------+------+\n",
    );
    assert_eq!(rendered_table, expected_table);
}

struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }

    fn gen_string(&mut self, max_chars: usize) -> String {
        const ALPHABET: &[char] = &[
            'a', 'Z', '0', ' ', '\n', '\r', '\t', '\0', '\u{7}', '"', '\\', '/', '語', '漢', '😊',
            '🚀', 'é', '\u{202e}', '\u{2066}', '\u{200e}', '\u{061c}', '\u{2028}', '\u{2029}',
            '\u{feff}',
        ];
        let len = self.gen_range(max_chars + 1);
        (0..len)
            .map(|_| ALPHABET[self.gen_range(ALPHABET.len())])
            .collect()
    }

    fn gen_value(&mut self, depth: usize) -> Value {
        let choice = if depth == 0 {
            self.gen_range(5)
        } else {
            self.gen_range(8)
        };
        match choice {
            0 => Value::Null,
            1 => Value::Bool(self.next_u64() & 1 == 1),
            2 => json!(self.next_u64() as i64),
            3 => json!((self.next_u64() % 100_000) as f64 / 37.0),
            4 => Value::String(self.gen_string(16)),
            5 => {
                let len = self.gen_range(5);
                Value::Array((0..len).map(|_| self.gen_value(depth - 1)).collect())
            }
            6 => {
                // Scalar array with possible trailing empty strings.
                let len = self.gen_range(5);
                Value::Array(
                    (0..len)
                        .map(|_| {
                            if self.gen_range(3) == 0 {
                                Value::String(String::new())
                            } else {
                                Value::String(self.gen_string(8))
                            }
                        })
                        .collect(),
                )
            }
            _ => {
                let len = self.gen_range(5);
                let mut map = Map::new();
                for idx in 0..len {
                    let key = format!("k{idx}_{}", self.gen_string(6));
                    map.insert(key, self.gen_value(depth - 1));
                }
                Value::Object(map)
            }
        }
    }
}

fn split_table_boxes(rendered: &str) -> Vec<Vec<&str>> {
    let lines: Vec<&str> = rendered.lines().collect();
    let mut boxes = Vec::new();
    let mut idx = 0;
    while idx < lines.len() {
        let start = idx;
        assert!(
            lines[idx].len() >= 4 && lines[idx].chars().all(|ch| ch == '-'),
            "expected top dashed border at line {idx}: {rendered}"
        );
        idx += 1;
        assert!(
            idx < lines.len() && lines[idx].starts_with('|') && lines[idx].ends_with('|'),
            "expected title row at line {idx}: {rendered}"
        );
        idx += 1;
        assert!(idx < lines.len(), "truncated box in: {rendered}");
        if lines[idx].chars().all(|ch| ch == '-') {
            idx += 1;
            boxes.push(lines[start..idx].to_vec());
        } else {
            assert!(
                lines[idx].starts_with('+') && lines[idx].ends_with('+'),
                "expected inner border at line {idx}: {rendered}"
            );
            idx += 1;
            while idx < lines.len() && !(lines[idx].starts_with('+') && lines[idx].ends_with('+')) {
                idx += 1;
            }
            assert!(idx < lines.len(), "unclosed table box in: {rendered}");
            idx += 1;
            boxes.push(lines[start..idx].to_vec());
        }
    }
    boxes
}

#[test]
fn pbt_serialized_chars_equals_json_utf8_scalar_count() {
    let mut rng = XorShift64::new(0x5EED_2026_0001);
    for case in 0..600 {
        let value = rng.gen_value(3);
        let fast = session::serialized_chars(&value).unwrap();
        let exact = serde_json::to_string(&value).unwrap().chars().count();
        assert_eq!(fast, exact, "case {case} failed for {value:?}");
    }
}

#[test]
fn pbt_table_rendering_preserves_box_widths_and_escapes_unsafe_chars() {
    let mut rng = XorShift64::new(0x5EED_2026_0002);
    for case in 0..400 {
        let title = rng.gen_string(12);
        let value = rng.gen_value(2);
        let rendered = output::render_line(&title, value.clone(), OutputFormat::Table).unwrap();
        let text_rendered = output::render_line(&title, value, OutputFormat::Text).unwrap();

        for (mode, content) in [("table", &rendered), ("text", &text_rendered)] {
            for ch in content.chars() {
                if ch == '\n' || (mode == "text" && ch == '\t') {
                    continue;
                }
                assert!(
                    !output::is_unsafe_terminal_char(ch),
                    "case {case} ({mode}) leaked unsafe char {ch:?} in {content:?}"
                );
            }
        }

        let boxes = split_table_boxes(&rendered);
        assert!(!boxes.is_empty(), "case {case} produced no table boxes");
        for (box_idx, table_box) in boxes.iter().enumerate() {
            let expected_width = table_box[0].width();
            for (row_idx, row) in table_box.iter().enumerate() {
                assert_eq!(
                    row.width(),
                    expected_width,
                    "case {case} box {box_idx} row {row_idx} width mismatch:\n{rendered}"
                );
            }
        }
    }
}

#[test]
fn pbt_summary_only_matches_streaming_summary_across_mixed_streams() {
    let mut rng = XorShift64::new(0x5EED_2026_0003);
    for case in 0..350 {
        let mut stream = Vec::new();
        if rng.gen_range(5) == 0 {
            stream.extend_from_slice("\u{feff}".as_bytes());
        }
        let lines = rng.gen_range(25);
        for _ in 0..lines {
            match rng.gen_range(7) {
                0 => {
                    let val = rng.gen_value(2);
                    stream.extend_from_slice(serde_json::to_string(&val).unwrap().as_bytes());
                }
                1 => stream.extend_from_slice(b"   \t\r"),
                2 => stream.extend_from_slice(b"not-valid-json"),
                3 => stream.extend_from_slice(b"{\"a\":1}{\"b\":2}"),
                4 => stream.extend_from_slice(&[0xFF, 0xFE, b'x']),
                5 => stream.extend_from_slice("\u{3000}".as_bytes()),
                _ => {
                    let obj = json!({
                        "type": "assistant",
                        "usage": if rng.gen_range(2) == 0 { Value::Null } else { json!({"in": 1}) },
                        "message": {"content": rng.gen_string(10)}
                    });
                    stream.extend_from_slice(obj.to_string().as_bytes());
                }
            }
            match rng.gen_range(3) {
                0 => stream.push(b'\n'),
                1 => stream.extend_from_slice(b"\r\n"),
                _ => {}
            }
        }

        let streamed =
            session::inspect(Cursor::new(&stream), Some(|_: Event<'_>| Ok(())), false).unwrap();
        let summary_only = session::inspect(
            Cursor::new(&stream),
            None::<fn(Event<'_>) -> rust_inspect_jsonl::error::Result<()>>,
            false,
        )
        .unwrap();
        assert_eq!(streamed, summary_only, "case {case} summary mismatch");
    }
}
