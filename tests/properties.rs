use rust_inspect_jsonl::error::Error;
use rust_inspect_jsonl::grammar;
use rust_inspect_jsonl::merge;
use rust_inspect_jsonl::output::{self, OutputFormat};
use rust_inspect_jsonl::report::TopList;
use rust_inspect_jsonl::session::{self, Event, Options};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io::{self, BufRead, Cursor, Read};
use unicode_width::UnicodeWidthStr;

struct FailingReader {
    prefix: Cursor<Vec<u8>>,
}

impl FailingReader {
    fn new(prefix: &[u8]) -> Self {
        Self {
            prefix: Cursor::new(prefix.to_vec()),
        }
    }
}

impl Read for FailingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.prefix.read(buf)?;
        if count > 0 {
            return Ok(count);
        }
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
        &Options::default(),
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
        &Options::default(),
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
    assert_eq!(rendered_text, "1\tassistant\tfirst,\ttext\t5\n");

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

        assert_eq!(text_rendered.lines().count(), 1, "case {case}");
        assert!(text_rendered.ends_with('\n'), "case {case}");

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

        let streamed = session::inspect(
            Cursor::new(&stream),
            Some(|_: Event<'_>| Ok(())),
            &Options::default(),
        )
        .unwrap();
        let summary_only = session::inspect(
            Cursor::new(&stream),
            None::<fn(Event<'_>) -> rust_inspect_jsonl::error::Result<()>>,
            &Options::default(),
        )
        .unwrap();
        assert_eq!(streamed, summary_only, "case {case} summary mismatch");
    }
}

#[test]
fn pbt_line_limit_skips_exactly_the_overlong_lines_for_any_chunking() {
    let mut rng = XorShift64::new(0x5EED_2026_0004);
    for case in 0..300 {
        let limit = 8 + rng.gen_range(24);
        let mut stream = Vec::new();
        let mut parsed = 0;
        let mut overlong = Vec::new();
        let lines = 1 + rng.gen_range(12);
        for number in 1..=lines {
            let text = "x".repeat(rng.gen_range(40));
            let line = json!({ "t": text }).to_string();
            if line.len() > limit {
                overlong.push(number as u64);
            } else {
                parsed += 1;
            }
            stream.extend_from_slice(line.as_bytes());
            if number < lines || rng.gen_range(2) == 0 {
                stream.push(b'\n');
            }
        }
        let options = Options {
            max_line_bytes: limit as u64,
            ..Options::default()
        };
        let capacity = 1 + rng.gen_range(50);
        let reader = io::BufReader::with_capacity(capacity, Cursor::new(&stream));
        let summary = session::inspect(reader, Some(|_: Event<'_>| Ok(())), &options).unwrap();
        assert_eq!(summary.parsed_lines, parsed, "case {case}");
        assert_eq!(summary.skipped_count, overlong.len() as u64);
        let skipped: Vec<u64> = summary
            .skipped_lines
            .iter()
            .map(|line| line.line_number)
            .collect();
        assert_eq!(skipped, overlong, "case {case}");
        assert!(
            summary
                .skipped_lines
                .iter()
                .all(|line| line.error == format!("line exceeds {limit} bytes"))
        );
    }
}

#[test]
fn an_endless_line_is_discarded_and_the_next_line_is_read() {
    let endless = io::repeat(b'x').take(64 * 1024 * 1024);
    let tail = Cursor::new(b"\n{\"type\":\"user\"}\n".to_vec());
    let options = Options {
        max_line_bytes: 1024,
        ..Options::default()
    };
    let mut lines = Vec::new();
    let summary = session::inspect(
        io::BufReader::new(endless.chain(tail)),
        Some(|event: Event<'_>| {
            lines.push(event.line_number);
            Ok(())
        }),
        &options,
    )
    .unwrap();
    assert_eq!(lines, [2]);
    assert_eq!(summary.skipped_count, 1);
}

#[test]
fn skipped_line_details_stop_at_the_cap_while_the_count_continues() {
    let input = "invalid\n".repeat(1500);
    let summary = session::inspect(
        Cursor::new(input),
        Some(|_: Event<'_>| Ok(())),
        &Options::default(),
    )
    .unwrap();
    assert_eq!(summary.skipped_count, 1500);
    assert_eq!(summary.skipped_lines.len(), 1000);
    assert_eq!(summary.skipped_lines[999].line_number, 1000);
}

#[test]
fn pbt_tool_results_resolve_like_a_model_of_calls_by_dialect_and_id() {
    let mut rng = XorShift64::new(0x5EED_2026_0005);
    for case in 0..300 {
        let mut model: HashMap<(bool, usize), String> = HashMap::new();
        let mut stream = String::new();
        let mut expected = Vec::new();
        for _ in 0..rng.gen_range(60) {
            let is_codex = rng.gen_range(2) == 0;
            let id = rng.gen_range(6);
            let is_call = rng.gen_range(2) == 0;
            let name = format!("Tool{}", rng.gen_range(5));
            let record = match (is_codex, is_call) {
                (false, true) => json!({"message": {"content": [
                    {"type": "tool_use", "id": format!("id-{id}"), "name": name, "input": {}}
                ]}}),
                (false, false) => json!({"message": {"content": [
                    {"type": "tool_result", "tool_use_id": format!("id-{id}"), "content": "ok"}
                ]}}),
                (true, true) => json!({"payload": {
                    "type": "function_call", "call_id": format!("id-{id}"), "name": name
                }}),
                (true, false) => json!({"payload": {
                    "type": "function_call_output", "call_id": format!("id-{id}"), "output": "ok"
                }}),
            };
            if is_call {
                model.insert((is_codex, id), name);
            }
            expected.push(model.get(&(is_codex, id)).cloned());
            stream.push_str(&record.to_string());
            stream.push('\n');
        }
        let mut resolved = Vec::new();
        session::inspect(
            Cursor::new(&stream),
            Some(|event: Event<'_>| {
                resolved.push(event.tool_name);
                Ok(())
            }),
            &Options::default(),
        )
        .unwrap();
        assert_eq!(resolved, expected, "case {case}: {stream}");
    }
}

#[test]
fn pbt_pascal_case_keeps_every_character_except_hyphens() {
    let mut rng = XorShift64::new(0x5EED_2026_0006);
    for case in 0..300 {
        let words: Vec<String> = (0..rng.gen_range(6))
            .map(|_| {
                let len = 1 + rng.gen_range(6);
                (0..len)
                    .map(|_| char::from(b'a' + rng.gen_range(26) as u8))
                    .collect()
            })
            .collect();
        let pascal = grammar::pascal_case(&words.join("-"));
        assert_eq!(pascal.to_lowercase(), words.concat(), "case {case}");
        let capitals = pascal.chars().filter(char::is_ascii_uppercase).count();
        assert_eq!(capitals, words.len(), "case {case}: {pascal}");
    }
}

#[test]
fn pbt_merge_keeps_each_log_in_order_and_sorts_ordered_logs_by_time() {
    let mut rng = XorShift64::new(0x5EED_2026_0007);
    for case in 0..200 {
        let is_ordered = rng.gen_range(2) == 0;
        let mut total = 0;
        let logs: Vec<(String, Cursor<String>)> = (0..1 + rng.gen_range(4))
            .map(|source| {
                let mut log = String::new();
                let mut time = 0;
                for _ in 0..rng.gen_range(20) {
                    time = if is_ordered {
                        time + rng.gen_range(5)
                    } else {
                        rng.gen_range(50)
                    };
                    log.push_str(&json!({ "timestamp": time }).to_string());
                    log.push('\n');
                    total += 1;
                }
                (format!("log-{source}"), Cursor::new(log))
            })
            .collect();
        let mut merged = Vec::new();
        let summaries = merge::merge(logs, &Options::default(), None, |event| {
            merged.push(event);
            Ok(())
        })
        .unwrap();

        assert_eq!(merged.len(), total, "case {case}");
        assert_eq!(
            summaries.iter().map(|s| s.parsed_lines).sum::<u64>(),
            total as u64
        );
        for summary in &summaries {
            let lines: Vec<u64> = merged
                .iter()
                .filter(|event| event["Source"].as_str() == summary.source.as_deref())
                .map(|event| event["LineNumber"].as_u64().unwrap())
                .collect();
            assert!(lines.is_sorted(), "case {case}");
        }
        if is_ordered {
            assert!(
                merged.is_sorted_by_key(|event| event["Timestamp"].as_u64()),
                "case {case}"
            );
        }
    }
}

#[test]
fn pbt_top_list_matches_a_model_that_scans_every_retained_record() {
    let mut rng = XorShift64::new(0x5EED_2026_0008);
    for case in 0..400 {
        let limit = rng.gen_range(12);
        let mut top = TopList::new(limit);
        let mut model: Vec<(u64, Option<String>, usize)> = Vec::new();
        for line in 0..rng.gen_range(80) {
            let score = rng.gen_range(10) as u64;
            let id = (rng.gen_range(4) > 0).then(|| format!("id-{}", rng.gen_range(15)));
            top.offer(
                score,
                id.as_deref(),
                &json!({"Record": "event", "Line": line}),
            )
            .unwrap();

            let position = model.partition_point(|item| item.0 >= score);
            if position >= limit {
                continue;
            }
            if let Some(existing) = model.iter().position(|item| id.is_some() && item.1 == id) {
                if existing < position {
                    continue;
                }
                model.remove(existing);
            }
            model.insert(position, (score, id, line));
            model.truncate(limit);
        }
        let expected: Vec<Value> = model
            .iter()
            .enumerate()
            .map(|(index, item)| json!({"Record": "event", "Rank": index + 1, "Line": item.2}))
            .collect();
        assert_eq!(top.finish().collect::<Vec<_>>(), expected, "case {case}");
    }
}
