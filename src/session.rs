use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{self, BufRead, Write};

use crate::error::{Result, other, target, write_stderr_line};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "PascalCase")]
pub struct Summary {
    pub parsed_lines: u64,
    pub skipped_lines: Vec<SkippedLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct SkippedLine {
    pub line_number: u64,
    pub error: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Event<'a> {
    pub line_number: u64,
    pub timestamp: Option<&'a str>,
    pub event_type: Option<&'a str>,
    pub tool_name: Option<String>,
    pub usage: &'a Value,
    pub payload: PayloadInfo<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct PayloadInfo<'a> {
    pub kind: &'a str,
    pub chars: usize,
}

pub fn inspect(
    mut reader: impl BufRead,
    mut emit: Option<impl FnMut(Event<'_>) -> Result<()>>,
    debug: bool,
) -> Result<Summary> {
    let mut summary = Summary::default();
    let mut tools = ToolCalls::default();
    let empty_usage = Value::Object(Default::default());
    let mut buffer = Vec::new();
    let mut line_number = 0_u64;

    loop {
        buffer.clear();
        let read = reader
            .read_until(b'\n', &mut buffer)
            .map_err(|error| target(format!("failed to read --session-log: {error}")))?;
        if read == 0 {
            break;
        }
        line_number = line_number
            .checked_add(1)
            .ok_or_else(|| target("--session-log exceeds the supported line count"))?;
        let parsed = std::str::from_utf8(&buffer)
            .map_err(|error| error.to_string())
            .and_then(|line| {
                if line.trim().is_empty() {
                    Ok(None)
                } else {
                    serde_json::from_str::<Value>(line)
                        .map(Some)
                        .map_err(|error| error.to_string())
                }
            });

        match parsed {
            Ok(None) => {}
            Ok(Some(value)) => {
                summary.parsed_lines += 1;
                if let Some(emit) = &mut emit {
                    emit(Event {
                        line_number,
                        timestamp: find_string(&value, &["timestamp", "created_at", "createdAt"]),
                        event_type: find_string(&value, &["type", "role"]),
                        tool_name: tools.observe(&value),
                        usage: find_usage(&value).unwrap_or(&empty_usage),
                        payload: payload_info(&value)?,
                    })?;
                }
            }
            Err(error) => {
                if debug {
                    write_stderr_line(format_args!("debug: skipped line {line_number}: {error}"));
                }
                summary
                    .skipped_lines
                    .push(SkippedLine { line_number, error });
            }
        }
    }
    Ok(summary)
}

fn find_string<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| field(value, key))
        .or_else(|| {
            value
                .get("message")
                .and_then(|item| find_string(item, keys))
        })
        .or_else(|| {
            value
                .get("payload")
                .and_then(|item| find_string(item, keys))
        })
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn find_usage(value: &Value) -> Option<&Value> {
    value
        .get("usage")
        .or_else(|| value.get("message")?.get("usage"))
        .or_else(|| {
            let payload = value.get("payload")?;
            payload.get("usage").or_else(|| {
                // A token_count record reports both cumulative and per-request usage.
                (field(payload, "type") == Some("token_count"))
                    .then(|| payload.get("info")?.get("last_token_usage"))
                    .flatten()
            })
        })
}

#[derive(Default)]
struct ToolCalls {
    claude: HashMap<String, String>,
    codex: HashMap<String, String>,
}

impl ToolCalls {
    fn observe(&mut self, value: &Value) -> Option<String> {
        // Observe every content item, even though the event shows only the first name.
        let mut first_name = None;
        for source in [Some(value), value.get("message")].into_iter().flatten() {
            if let Some(content) = source.get("content") {
                let items = content
                    .as_array()
                    .map_or(std::slice::from_ref(content), Vec::as_slice);
                for item in items {
                    let name = match field(item, "type") {
                        Some("tool_use") => remember_call(&mut self.claude, item, "id"),
                        Some("tool_result") => complete_call(&mut self.claude, item, "tool_use_id"),
                        _ => tool_name(item).map(str::to_owned),
                    };
                    if first_name.is_none() {
                        first_name = name;
                    }
                }
            }
        }
        if let Some(payload) = value.get("payload") {
            let name = match field(payload, "type") {
                Some("function_call" | "custom_tool_call") => {
                    remember_call(&mut self.codex, payload, "call_id")
                }
                Some("function_call_output" | "custom_tool_call_output") => {
                    complete_call(&mut self.codex, payload, "call_id")
                }
                _ => None,
            };
            first_name = first_name.or(name);
        }
        first_name
    }
}

fn call_id<'a>(item: &'a Value, key: &str) -> Option<&'a str> {
    field(item, key).filter(|id| !id.is_empty())
}

fn remember_call(calls: &mut HashMap<String, String>, item: &Value, key: &str) -> Option<String> {
    let name = tool_name(item)?.to_owned();
    if let Some(id) = call_id(item, key) {
        calls.insert(id.to_owned(), name.clone());
    }
    Some(name)
}

fn complete_call(calls: &mut HashMap<String, String>, item: &Value, key: &str) -> Option<String> {
    let matched = call_id(item, key).and_then(|id| calls.remove(id));
    tool_name(item).map(str::to_owned).or(matched)
}

fn tool_name(value: &Value) -> Option<&str> {
    field(value, "name")
        .or_else(|| field(value, "tool_name"))
        .or_else(|| field(value.get("function")?, "name"))
}

fn payload_info(value: &Value) -> Result<PayloadInfo<'_>> {
    let payload = value
        .get("message")
        .or_else(|| value.get("payload"))
        .unwrap_or(value);
    let content = payload.get("content").unwrap_or(payload);
    // For Codex tool records, report the size of the arguments or output
    // rather than the whole wrapper. Keep the tool record type as the kind.
    let tool_payload = match field(content, "type") {
        Some("function_call") => content.get("arguments"),
        Some("custom_tool_call") => content.get("input"),
        Some("function_call_output" | "custom_tool_call_output") => content.get("output"),
        _ => None,
    };
    Ok(PayloadInfo {
        kind: payload_kind(content),
        chars: content_chars(tool_payload.unwrap_or(content))?,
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

fn content_chars(value: &Value) -> Result<usize> {
    match value {
        Value::String(text) => Ok(text.chars().count()),
        Value::Array(items) => items
            .iter()
            .try_fold(0, |count, item| Ok(count + content_chars(item)?)),
        Value::Object(map) => {
            if let Some(content) = map
                .get("text")
                .or_else(|| map.get("content"))
                .or_else(|| map.get("input"))
            {
                content_chars(content)
            } else {
                serialized_chars(value)
            }
        }
        Value::Null => Ok(0),
        _ => serialized_chars(value),
    }
}

fn serialized_chars(value: &Value) -> Result<usize> {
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

    #[test]
    fn fallback_sizing_counts_serialized_unicode_and_escapes() {
        let value = json!({"message": "語\n😊"});
        assert_eq!(
            content_chars(&value).unwrap(),
            value.to_string().chars().count()
        );
    }
}
