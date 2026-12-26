use serde::Serialize;
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::io::{self, BufRead, Write};

use crate::bounded::BoundedMap;
use crate::error::{Result, other, target, write_stderr_line};

const MAX_RETAINED_BUFFER_CAPACITY: usize = 64 * 1024;

const MAX_SKIPPED_LINES: usize = 1000;
const MAX_PENDING_CALLS: usize = 16_384;
const MAX_COMPLETED_CALLS: usize = 1024;
/// Longer IDs and names are not remembered for matching later records.
pub(crate) const MAX_TRACKED_TEXT_BYTES: usize = 1024;

/// Version of the output record schema, independent of the crate version.
pub const SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_MAX_LINE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Longest accepted line, excluding its newline. Longer lines are skipped.
    pub max_line_bytes: u64,
    /// Report each skipped line on stderr.
    pub debug: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            max_line_bytes: DEFAULT_MAX_LINE_BYTES,
            debug: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Summary {
    pub record: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub schema_version: u32,
    pub parsed_lines: u64,
    pub skipped_count: u64,
    /// The first skipped lines; `skipped_count` covers all of them.
    pub skipped_lines: Vec<SkippedLine>,
}

impl Default for Summary {
    fn default() -> Self {
        Self {
            record: "summary",
            source: None,
            schema_version: SCHEMA_VERSION,
            parsed_lines: 0,
            skipped_count: 0,
            skipped_lines: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct SkippedLine {
    pub line_number: u64,
    pub error: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Dialect {
    Claude,
    Codex,
    Unknown,
}

impl Dialect {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRole {
    Call,
    Result,
    /// A record that names a tool without being a call or a result.
    Mention,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolUse {
    pub id: Option<String>,
    pub role: ToolRole,
    pub name: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Event<'a> {
    pub record: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub line_number: u64,
    pub timestamp: Option<&'a Value>,
    pub dialect: Dialect,
    pub event_type: Option<&'a str>,
    pub tool_name: Option<String>,
    pub tool_names: Vec<String>,
    pub usage: Cow<'a, Map<String, Value>>,
    pub payload: PayloadInfo<'a>,
    #[serde(skip)]
    pub tool_uses: Vec<ToolUse>,
    /// Identifies the request that `usage` belongs to, across repeated records.
    #[serde(skip)]
    pub usage_id: Option<Cow<'a, str>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct PayloadInfo<'a> {
    pub kind: &'a str,
    pub kinds: Vec<&'a str>,
    pub chars: usize,
}

#[derive(Clone, Copy)]
enum CodexToolKind {
    Call { default_name: Option<&'static str> },
    Output,
}

fn classify_codex_tool(kind: &str) -> Option<CodexToolKind> {
    match kind {
        "function_call" | "custom_tool_call" | "mcp_tool_call" => {
            Some(CodexToolKind::Call { default_name: None })
        }
        "local_shell_call" => Some(CodexToolKind::Call {
            default_name: Some("local_shell"),
        }),
        "web_search_call" => Some(CodexToolKind::Call {
            default_name: Some("web_search"),
        }),
        "function_call_output"
        | "custom_tool_call_output"
        | "local_shell_call_output"
        | "web_search_call_output"
        | "mcp_tool_call_output" => Some(CodexToolKind::Output),
        _ => None,
    }
}

/// Pulls one parsed JSON object at a time from a JSONL stream.
pub struct Inspector<R> {
    reader: R,
    options: Options,
    buffer: Vec<u8>,
    line_number: u64,
    summary: Summary,
    tools: ToolCalls,
}

enum Line {
    End,
    Complete,
    TooLong,
}

impl<R: BufRead> Inspector<R> {
    pub fn new(reader: R, options: Options) -> Self {
        Self {
            reader,
            options,
            buffer: Vec::new(),
            line_number: 0,
            summary: Summary::default(),
            tools: ToolCalls::default(),
        }
    }

    /// Returns the next JSON object with its line number, recording skipped lines.
    pub fn next_value(&mut self) -> Result<Option<(u64, Value)>> {
        loop {
            let line = self
                .read_line()
                .map_err(|error| target(format!("failed to read the session log: {error}")))?;
            if matches!(line, Line::End) {
                return Ok(None);
            }
            self.line_number = self
                .line_number
                .checked_add(1)
                .ok_or_else(|| target("the session log exceeds the supported line count"))?;
            let parsed = match line {
                Line::TooLong => Err(format!(
                    "line exceeds {} bytes",
                    self.options.max_line_bytes
                )),
                _ => parse_line(&self.buffer, self.line_number),
            };
            match parsed {
                Ok(None) => {}
                Ok(Some(value)) => {
                    self.summary.parsed_lines += 1;
                    return Ok(Some((self.line_number, value)));
                }
                Err(error) => self.skip(error),
            }
        }
    }

    /// Normalizes a value from `next_value`. Pairing relies on calls in log order.
    pub fn event<'v>(&mut self, line_number: u64, value: &'v Value) -> Result<Event<'v>> {
        let tool_uses = self.tools.observe(value);
        let tool_names: Vec<String> = tool_uses.iter().map(|tool| tool.name.clone()).collect();
        Ok(Event {
            record: "event",
            source: None,
            line_number,
            timestamp: find_field(value, &["timestamp", "created_at", "createdAt"], |item| {
                (item.is_string() || item.is_number()).then_some(item)
            }),
            dialect: dialect(value),
            event_type: find_string(value, &["type", "role"]),
            tool_name: tool_names.first().cloned(),
            tool_names,
            usage: find_usage(value).map_or_else(|| Cow::Owned(Map::new()), Cow::Borrowed),
            payload: payload_info(value)?,
            tool_uses,
            usage_id: usage_id(value),
        })
    }

    pub fn into_summary(self) -> Summary {
        self.summary
    }

    fn skip(&mut self, error: String) {
        let line_number = self.line_number;
        if self.options.debug {
            write_stderr_line(format_args!("debug: skipped line {line_number}: {error}"));
        }
        self.summary.skipped_count += 1;
        if self.summary.skipped_lines.len() < MAX_SKIPPED_LINES {
            self.summary
                .skipped_lines
                .push(SkippedLine { line_number, error });
        }
    }

    /// Reads one line without its newline. The excess of an overlong line is
    /// discarded as it is read, so it never accumulates in memory.
    fn read_line(&mut self) -> io::Result<Line> {
        self.buffer.clear();
        if self.buffer.capacity() > MAX_RETAINED_BUFFER_CAPACITY {
            self.buffer.shrink_to(MAX_RETAINED_BUFFER_CAPACITY);
        }
        let mut started = false;
        let mut too_long = false;
        loop {
            let chunk = match self.reader.fill_buf() {
                Ok(chunk) => chunk,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            let at_end = chunk.is_empty();
            if at_end && !started {
                return Ok(Line::End);
            }
            started = true;
            let newline = chunk.iter().position(|byte| *byte == b'\n');
            let part = &chunk[..newline.unwrap_or(chunk.len())];
            too_long |= (self.buffer.len() + part.len()) as u64 > self.options.max_line_bytes;
            if !too_long {
                self.buffer.extend_from_slice(part);
            }
            let consumed = part.len() + usize::from(newline.is_some());
            self.reader.consume(consumed);
            if at_end || newline.is_some() {
                return Ok(if too_long {
                    Line::TooLong
                } else {
                    Line::Complete
                });
            }
        }
    }
}

pub fn inspect(
    reader: impl BufRead,
    mut emit: Option<impl FnMut(Event<'_>) -> Result<()>>,
    options: &Options,
) -> Result<Summary> {
    let mut inspector = Inspector::new(reader, options.clone());
    while let Some((line_number, value)) = inspector.next_value()? {
        if let Some(emit) = &mut emit {
            emit(inspector.event(line_number, &value)?)?;
        }
    }
    Ok(inspector.into_summary())
}

fn parse_line(buffer: &[u8], line_number: u64) -> std::result::Result<Option<Value>, String> {
    if line_number == 1 {
        if buffer.starts_with(&[0xFF, 0xFE]) {
            return Err("UTF-16 LE BOM detected; expected UTF-8 JSONL".to_string());
        }
        if buffer.starts_with(&[0xFE, 0xFF]) {
            return Err("UTF-16 BE BOM detected; expected UTF-8 JSONL".to_string());
        }
    }
    let raw = std::str::from_utf8(buffer).map_err(|error| error.to_string())?;
    let line = if line_number == 1 {
        raw.strip_prefix('\u{feff}').unwrap_or(raw)
    } else {
        raw
    };
    if line.trim_ascii().is_empty() {
        Ok(None)
    } else {
        match serde_json::from_str::<Value>(line) {
            Ok(value) if value.is_object() => Ok(Some(value)),
            Ok(_) => Err("not a JSON object".to_string()),
            Err(error) => Err(error.to_string()),
        }
    }
}

fn find_field<'a, T>(
    value: &'a Value,
    keys: &[&str],
    accept: impl Fn(&'a Value) -> Option<T> + Copy,
) -> Option<T> {
    keys.iter()
        .find_map(|key| value.get(key).and_then(accept))
        .or_else(|| find_field(value.get("message")?, keys, accept))
        .or_else(|| find_field(value.get("payload")?, keys, accept))
}

fn find_string<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    find_field(value, keys, Value::as_str)
}

fn dialect(value: &Value) -> Dialect {
    let is_object = |key: &str| value.get(key).is_some_and(Value::is_object);
    let kind = field(value, "type");
    if is_object("payload") || kind.and_then(classify_codex_tool).is_some() {
        Dialect::Codex
    } else if is_object("message")
        || field(value, "sessionId").is_some()
        || matches!(kind, Some("user" | "assistant"))
    {
        Dialect::Claude
    } else {
        Dialect::Unknown
    }
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn find_usage(value: &Value) -> Option<&Map<String, Value>> {
    value
        .get("usage")
        .and_then(Value::as_object)
        .or_else(|| value.get("message")?.get("usage")?.as_object())
        .or_else(|| {
            let payload = value.get("payload")?;
            payload.get("usage").and_then(Value::as_object).or_else(|| {
                // A token_count record reports both cumulative and per-request usage.
                (field(payload, "type") == Some("token_count"))
                    .then(|| payload.get("info")?.get("last_token_usage")?.as_object())
                    .flatten()
            })
        })
}

/// Claude Code writes one record per content block and repeats the message usage on
/// each. Codex repeats a token_count whose cumulative usage has not advanced.
fn usage_id(value: &Value) -> Option<Cow<'_, str>> {
    let id = match value.get("message").and_then(|item| call_id(item, "id")) {
        Some(id) => Cow::Borrowed(id),
        None => {
            let payload = value.get("payload")?;
            if field(payload, "type") != Some("token_count") {
                return None;
            }
            let total = payload.get("info")?.get("total_token_usage")?;
            Cow::Owned(total.as_object().map(|_| total.to_string())?)
        }
    };
    (id.len() <= MAX_TRACKED_TEXT_BYTES).then_some(id)
}

/// Tool names by call ID. Completed calls stay for a while to name repeated results.
struct CallNames {
    pending: BoundedMap<String>,
    completed: BoundedMap<String>,
}

impl Default for CallNames {
    fn default() -> Self {
        Self {
            pending: BoundedMap::new(MAX_PENDING_CALLS),
            completed: BoundedMap::new(MAX_COMPLETED_CALLS),
        }
    }
}

impl CallNames {
    fn call(
        &mut self,
        item: &Value,
        id: Option<&str>,
        default_name: Option<&str>,
    ) -> Option<ToolUse> {
        let name = tool_name(item).or(default_name)?.to_owned();
        if let Some(id) = id {
            if id.len().max(name.len()) <= MAX_TRACKED_TEXT_BYTES {
                self.pending.insert(id, name.clone());
            }
        }
        Some(ToolUse {
            role: ToolRole::Call,
            id: id
                .filter(|id| id.len() <= MAX_TRACKED_TEXT_BYTES)
                .map(str::to_owned),
            name,
        })
    }

    fn result(&mut self, item: &Value, id: Option<&str>) -> Option<ToolUse> {
        let matched = id.and_then(|id| match self.pending.remove(id) {
            Some(name) => {
                self.completed.insert(id, name.clone());
                Some(name)
            }
            None => self.completed.get(id).cloned(),
        });
        Some(ToolUse {
            role: ToolRole::Result,
            id: id
                .filter(|id| id.len() <= MAX_TRACKED_TEXT_BYTES)
                .map(str::to_owned),
            name: tool_name(item).map(str::to_owned).or(matched)?,
        })
    }
}

#[derive(Default)]
struct ToolCalls {
    claude: CallNames,
    codex: CallNames,
}

impl ToolCalls {
    /// Returns every tool the record names, in order of appearance.
    fn observe(&mut self, value: &Value) -> Vec<ToolUse> {
        let mention = |name: &str| ToolUse {
            role: ToolRole::Mention,
            id: None,
            name: name.to_owned(),
        };
        let mut tools = Vec::new();
        for source in [Some(value), value.get("message")].into_iter().flatten() {
            if let Some(content) = source.get("content") {
                let items = content
                    .as_array()
                    .map_or(std::slice::from_ref(content), Vec::as_slice);
                for item in items {
                    tools.extend(match field(item, "type") {
                        Some("tool_use" | "server_tool_use" | "mcp_tool_use") => {
                            self.claude.call(item, call_id(item, "id"), None)
                        }
                        Some(kind) if kind == "tool_result" || kind.ends_with("_tool_result") => {
                            self.claude.result(item, call_id(item, "tool_use_id"))
                        }
                        _ => field(item, "tool_name").map(mention),
                    });
                }
            }
        }

        let codex_target = value.get("payload").unwrap_or(value);
        if let Some(role) = field(codex_target, "type").and_then(classify_codex_tool) {
            let id = codex_call_id(codex_target);
            tools.extend(match role {
                CodexToolKind::Call { default_name } => {
                    self.codex.call(codex_target, id, default_name)
                }
                CodexToolKind::Output => self.codex.result(codex_target, id),
            });
        }

        if tools.is_empty() {
            tools.extend(find_string(value, &["tool_name"]).map(mention));
        }
        tools
    }
}

fn call_id<'a>(item: &'a Value, key: &str) -> Option<&'a str> {
    field(item, key).filter(|id| !id.is_empty())
}

fn codex_call_id(item: &Value) -> Option<&str> {
    call_id(item, "call_id").or_else(|| call_id(item, "id"))
}

fn tool_name(value: &Value) -> Option<&str> {
    field(value, "name")
        .or_else(|| field(value, "tool_name"))
        .or_else(|| field(value.get("function")?, "name"))
}

fn codex_tool_payload<'a>(kind: &str, record: &'a Value) -> Option<&'a Value> {
    match kind {
        "function_call" => record.get("arguments"),
        "custom_tool_call" => record.get("input"),
        "local_shell_call" | "web_search_call" => record
            .get("action")
            .or_else(|| record.get("input"))
            .or_else(|| record.get("arguments")),
        "mcp_tool_call" => record.get("arguments").or_else(|| record.get("input")),
        "function_call_output"
        | "custom_tool_call_output"
        | "local_shell_call_output"
        | "web_search_call_output"
        | "mcp_tool_call_output" => record.get("output"),
        _ => None,
    }
}

fn payload_info(value: &Value) -> Result<PayloadInfo<'_>> {
    let payload = value
        .get("message")
        .filter(|v| !v.is_null())
        .or_else(|| value.get("payload"))
        .unwrap_or(value);

    // For Codex tool records, report the size of the arguments, action, or output
    // rather than the wrapping record, and keep the tool record type as the kind.
    if let Some((kind, role)) =
        field(payload, "type").and_then(|kind| classify_codex_tool(kind).map(|role| (kind, role)))
    {
        let chars = match (role, codex_tool_payload(kind, payload)) {
            (CodexToolKind::Call { .. }, Some(inner)) => raw_value_chars(inner)?,
            (CodexToolKind::Output, Some(inner)) => tool_output_chars(inner)?,
            (_, None) => serialized_chars(payload)?,
        };
        return Ok(PayloadInfo {
            kind,
            kinds: vec![kind],
            chars,
        });
    }

    if field(payload, "type") == Some("reasoning") {
        if let Some(content) = payload
            .get("content")
            .filter(|v| !v.is_null() && !matches!(v, Value::Array(items) if items.is_empty()))
        {
            return Ok(PayloadInfo {
                kind: payload_kind(content),
                kinds: payload_kinds(content),
                chars: content_item_chars(content)?,
            });
        }
        let chars = if let Some(summary) = payload.get("summary").filter(|v| !v.is_null()) {
            content_item_chars(summary)?
        } else if let Some(text) = payload.get("text") {
            raw_value_chars(text)?
        } else {
            0
        };
        return Ok(PayloadInfo {
            kind: "reasoning",
            kinds: vec!["reasoning"],
            chars,
        });
    }

    let content = payload
        .get("content")
        .filter(|v| !v.is_null())
        .unwrap_or(payload);
    Ok(PayloadInfo {
        kind: payload_kind(content),
        kinds: payload_kinds(content),
        chars: content_item_chars(content)?,
    })
}

fn payload_kind(value: &Value) -> &str {
    match value {
        Value::String(_) => "text",
        Value::Array(items) => items
            .iter()
            .find_map(|item| field(item, "type"))
            .unwrap_or("array"),
        Value::Object(_) => field(value, "type").unwrap_or("object"),
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
    }
}

/// The type of every typed content item in order, or the single overall kind.
fn payload_kinds(value: &Value) -> Vec<&str> {
    let kinds: Vec<&str> = value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| field(item, "type"))
        .collect();
    if kinds.is_empty() {
        vec![payload_kind(value)]
    } else {
        kinds
    }
}

fn raw_value_chars(value: &Value) -> Result<usize> {
    match value {
        Value::String(text) => Ok(text.chars().count()),
        Value::Null => Ok(0),
        _ => serialized_chars(value),
    }
}

fn tool_output_chars(value: &Value) -> Result<usize> {
    match value {
        Value::Array(items) => items
            .iter()
            .try_fold(0, |count, item| Ok(count + content_item_chars(item)?)),
        other => raw_value_chars(other),
    }
}

fn content_item_chars(value: &Value) -> Result<usize> {
    match value {
        Value::String(text) => Ok(text.chars().count()),
        Value::Array(items) => items
            .iter()
            .try_fold(0, |count, item| Ok(count + content_item_chars(item)?)),
        Value::Object(map) => match field(value, "type") {
            Some("text" | "input_text" | "output_text" | "summary_text" | "reasoning_text") => map
                .get("text")
                .map_or_else(|| serialized_chars(value), raw_value_chars),
            Some("thinking") => map.get("thinking").map_or(Ok(0), raw_value_chars),
            Some("redacted_thinking") => Ok(0),
            Some("tool_use" | "server_tool_use" | "mcp_tool_use") => {
                map.get("input").map_or(Ok(0), raw_value_chars)
            }
            Some(kind) if kind == "tool_result" || kind.ends_with("_tool_result") => {
                map.get("content").map_or(Ok(0), tool_output_chars)
            }
            _ => serialized_chars(value),
        },
        Value::Null => Ok(0),
        _ => serialized_chars(value),
    }
}

pub fn serialized_chars(value: &Value) -> Result<usize> {
    #[derive(Default)]
    struct Counter(usize);

    impl Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            // Every UTF-8 scalar has exactly one non-continuation byte, even
            // if the serializer sends a scalar across multiple writes.
            self.0 += bytes
                .iter()
                .filter(|byte| *byte & 0b1100_0000 != 0b1000_0000)
                .count();
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut counter = Counter::default();
    serde_json::to_writer(&mut counter, value).map_err(|error| other(error.to_string()))?;
    Ok(counter.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Cursor;

    fn collect_events(input: &[u8]) -> (Vec<Value>, Summary) {
        let mut events = Vec::new();
        let summary = inspect(
            Cursor::new(input),
            Some(|event: Event<'_>| {
                events.push(serde_json::to_value(&event).unwrap());
                Ok(())
            }),
            &Options::default(),
        )
        .unwrap();
        (events, summary)
    }

    #[test]
    fn fallback_sizing_counts_serialized_unicode_and_escapes() {
        let value = json!({"message": "語\n😊"});
        assert_eq!(
            content_item_chars(&value).unwrap(),
            value.to_string().chars().count()
        );
    }

    #[test]
    fn null_usage_falls_back_to_nested_object_or_empty_map() {
        let input = concat!(
            r#"{"type":"assistant","usage":null,"message":{"usage":{"input_tokens":5}}}"#,
            "\n",
            r#"{"type":"user","usage":null}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":null}}}"#,
            "\n",
        );
        let (events, summary) = collect_events(input.as_bytes());
        assert_eq!(summary.parsed_lines, 3);
        assert_eq!(events[0]["Usage"], json!({"input_tokens": 5}));
        assert_eq!(events[1]["Usage"], json!({}));
        assert_eq!(events[2]["Usage"], json!({}));
    }

    #[test]
    fn null_message_falls_back_to_payload_or_top_level_content() {
        let input = concat!(
            r#"{"message":null,"payload":{"type":"function_call","name":"f","arguments":"{}"}}"#,
            "\n",
            r#"{"message":null,"type":"user","content":"hello"}"#,
            "\n",
            r#"{"message":null}"#,
        );
        let (events, _) = collect_events(input.as_bytes());
        let payloads: Vec<_> = events.iter().map(|event| &event["Payload"]).collect();
        assert_eq!(
            payloads,
            [
                &json!({"Kind": "function_call", "Kinds": ["function_call"], "Chars": 2}),
                &json!({"Kind": "text", "Kinds": ["text"], "Chars": 5}),
                &json!({"Kind": "object", "Kinds": ["object"], "Chars": 16}),
            ]
        );
    }

    #[test]
    fn tool_use_inputs_count_whole_argument_objects_without_inner_unwrap() {
        let write_input = json!({"file_path": "/tmp/very/long/path", "content": "xy"});
        let edit_input = json!({"file_path": "a", "old_string": "b", "new_string": "c"});
        let line1 = json!({
            "type": "assistant",
            "message": {
                "content": [{
                    "type": "tool_use",
                    "id": "w1",
                    "name": "Write",
                    "input": write_input,
                }]
            }
        });
        let line2 = json!({
            "type": "assistant",
            "message": {
                "content": [{
                    "type": "tool_use",
                    "id": "e1",
                    "name": "Edit",
                    "input": edit_input,
                }]
            }
        });
        let payload = format!("{line1}\n{line2}\n");
        let (events, _) = collect_events(payload.as_bytes());
        assert_eq!(
            events[0]["Payload"],
            json!({
                "Kind": "tool_use", "Kinds": ["tool_use"],
                "Chars": write_input.to_string().chars().count()
            })
        );
        assert_eq!(
            events[1]["Payload"],
            json!({
                "Kind": "tool_use", "Kinds": ["tool_use"],
                "Chars": edit_input.to_string().chars().count()
            })
        );
    }

    #[test]
    fn thinking_excludes_signature_and_redacted_thinking_is_zero() {
        let input = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"abc","signature":"VERY_LONG_SIG"}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"redacted_thinking","data":"ENCRYPTED_BLOB"}]}}"#,
            "\n",
        );
        let (events, _) = collect_events(input.as_bytes());
        assert_eq!(
            events[0]["Payload"],
            json!({"Kind": "thinking", "Kinds": ["thinking"], "Chars": 3})
        );
        assert_eq!(
            events[1]["Payload"],
            json!({"Kind": "redacted_thinking", "Kinds": ["redacted_thinking"], "Chars": 0})
        );
    }

    #[test]
    fn codex_reasoning_with_null_content_uses_summary_and_ignores_encrypted_content() {
        let input = concat!(
            r#"{"type":"response_item","payload":{"type":"reasoning","content":null,"summary":[{"type":"summary_text","text":"hello"}],"encrypted_content":"SECRET_BLOB"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"reasoning","summary":[],"encrypted_content":"SECRET_BLOB"}}"#,
            "\n",
        );
        let (events, _) = collect_events(input.as_bytes());
        assert_eq!(
            events[0]["Payload"],
            json!({"Kind": "reasoning", "Kinds": ["reasoning"], "Chars": 5})
        );
        assert_eq!(
            events[1]["Payload"],
            json!({"Kind": "reasoning", "Kinds": ["reasoning"], "Chars": 0})
        );
    }

    #[test]
    fn codex_builtin_tools_and_top_level_calls_resolve_names_and_payloads() {
        let shell_action = json!({"type": "exec", "command": ["cargo", "test"]});
        let search_action = json!({"type": "search", "query": "jsonl"});
        let lines = [
            json!({
                "type": "response_item",
                "payload": {
                    "type": "local_shell_call",
                    "call_id": "sh1",
                    "action": shell_action,
                }
            }),
            json!({
                "type": "response_item",
                "payload": {
                    "type": "local_shell_call_output",
                    "call_id": "sh1",
                    "output": "ok"
                }
            }),
            json!({
                "type": "response_item",
                "payload": {
                    "type": "web_search_call",
                    "id": "ws1",
                    "action": search_action,
                }
            }),
            json!({
                "type": "function_call",
                "name": "top_search",
                "call_id": "top1",
                "arguments": "{}"
            }),
            json!({
                "type": "function_call_output",
                "call_id": "top1",
                "output": "done"
            }),
            json!({
                "type": "assistant",
                "message": {
                    "content": [{"type": "text", "text": "plain", "name": "not-a-tool"}]
                }
            }),
        ];
        let joined = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let (events, _) = collect_events(joined.as_bytes());

        assert_eq!(events[0]["ToolName"], "local_shell");
        assert_eq!(
            events[0]["Payload"],
            json!({
                "Kind": "local_shell_call", "Kinds": ["local_shell_call"],
                "Chars": shell_action.to_string().chars().count()
            })
        );
        assert_eq!(events[1]["ToolName"], "local_shell");
        assert_eq!(
            events[1]["Payload"],
            json!({"Kind": "local_shell_call_output", "Kinds": ["local_shell_call_output"], "Chars": 2})
        );
        assert_eq!(events[2]["ToolName"], "web_search");
        assert_eq!(
            events[2]["Payload"],
            json!({
                "Kind": "web_search_call", "Kinds": ["web_search_call"],
                "Chars": search_action.to_string().chars().count()
            })
        );
        assert_eq!(events[3]["ToolName"], "top_search");
        assert_eq!(
            events[3]["Payload"],
            json!({"Kind": "function_call", "Kinds": ["function_call"], "Chars": 2})
        );
        assert_eq!(events[4]["ToolName"], "top_search");
        assert_eq!(
            events[4]["Payload"],
            json!({"Kind": "function_call_output", "Kinds": ["function_call_output"], "Chars": 4})
        );
        assert_eq!(events[5]["ToolName"], Value::Null);
    }

    #[test]
    fn utf8_bom_is_accepted_on_first_line_and_utf16_bom_or_unicode_space_is_flagged() {
        let (events, summary) = collect_events("\u{feff}{\"type\":\"user\"}\n".as_bytes());
        assert_eq!(summary.parsed_lines, 1);
        assert!(summary.skipped_lines.is_empty());
        assert_eq!(events[0]["EventType"], "user");

        let (events, summary) = collect_events("\u{feff}\r\n".as_bytes());
        assert!(events.is_empty());
        assert_eq!(summary.parsed_lines, 0);
        assert!(summary.skipped_lines.is_empty());

        let (_, utf16_summary) = collect_events(&[0xFF, 0xFE, b'{', 0x00, b'}', 0x00]);
        assert_eq!(utf16_summary.parsed_lines, 0);
        assert_eq!(utf16_summary.skipped_lines.len(), 1);
        assert!(utf16_summary.skipped_lines[0].error.contains("UTF-16"));

        let (_, nbsp_summary) = collect_events("\u{3000}\n".as_bytes());
        assert_eq!(nbsp_summary.parsed_lines, 0);
        assert_eq!(nbsp_summary.skipped_lines.len(), 1);
    }
}
