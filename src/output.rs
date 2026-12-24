use clap::ValueEnum;
use serde::Serialize;
use serde_json::Value;
use std::io::{self, Write};
use unicode_width::UnicodeWidthStr;

use crate::error::{Result, other};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    Json,
    Text,
    Table,
}

pub fn write_json_line<W: Write, T: Serialize>(mut out: W, record: &T) -> io::Result<()> {
    serde_json::to_writer(&mut out, record).map_err(|error| match error.io_error_kind() {
        Some(kind) => io::Error::new(kind, error),
        None => io::Error::other(error),
    })?;
    out.write_all(b"\n")
}

pub fn render_line(title: &str, value: Value, format: OutputFormat) -> Result<String> {
    let mut out = String::new();
    match format {
        OutputFormat::Json => {
            out = serde_json::to_string(&value).map_err(|error| other(error.to_string()))?;
            out.push('\n');
        }
        OutputFormat::Text => text(&value, &mut out),
        OutputFormat::Table => table(title, &value, &mut out),
    }
    Ok(out)
}

fn scalar(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(string) => string.clone(),
        other => other.to_string(),
    }
}

pub fn is_unsafe_terminal_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

// Keep user-controlled strings from changing text columns, spoofing directionality,
// or moving the cursor. Table cells still support multiline values and expand tabs.
fn visible(value: &str, multiline: bool) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        match ch {
            '\n' if multiline => out.push(ch),
            '\t' if multiline => out.push_str("    "),
            ch if ch.is_control() => out.extend(ch.escape_debug()),
            ch if is_unsafe_terminal_char(ch) => out.extend(ch.escape_unicode()),
            ch => out.push(ch),
        }
    }
    out
}

fn is_scalar(value: &Value) -> bool {
    !matches!(value, Value::Array(_) | Value::Object(_))
}

/// Renders a value as one text column, with nested values as compact JSON.
fn column(value: &Value) -> String {
    let nested = |value: &Value| {
        if is_scalar(value) {
            scalar(value)
        } else {
            value.to_string()
        }
    };
    let joined = match value {
        Value::Array(items) => items.iter().map(nested).collect::<Vec<_>>().join(","),
        Value::Object(map) => map
            .iter()
            .map(|(key, value)| format!("{key}={}", nested(value)))
            .collect::<Vec<_>>()
            .join(","),
        value => return visible(&scalar(value), false),
    };
    if joined.is_empty() {
        scalar(&Value::Null)
    } else {
        visible(&joined, false)
    }
}

/// Writes one line per record. A record type always has the same columns: its
/// fields in order, with the fields of `Payload` in place of `Payload`.
fn text(value: &Value, out: &mut String) {
    let columns = match value {
        Value::Object(map) => map
            .iter()
            .flat_map(|(key, value)| match value {
                Value::Object(payload) if key == "Payload" => {
                    payload.values().map(column).collect()
                }
                value => vec![column(value)],
            })
            .collect(),
        value => vec![column(value)],
    };
    out.push_str(&columns.join("\t"));
    out.push('\n');
}

fn cell_lines(value: &Value) -> Vec<String> {
    let rendered = match value {
        Value::Array(items) => items.iter().map(scalar).collect::<Vec<_>>().join("\n"),
        value => scalar(value),
    };
    let rendered = visible(&rendered, true);
    rendered.split('\n').map(str::to_string).collect()
}

fn pad(value: &str, width: usize) -> String {
    format!("{value}{}", " ".repeat(width.saturating_sub(value.width())))
}

fn table(title: &str, value: &Value, out: &mut String) {
    let title = &visible(title, false);
    match value {
        Value::Object(map) => {
            let rows: Vec<(String, Vec<String>)> = map
                .iter()
                .filter(|(_, value)| {
                    is_scalar(value)
                        || matches!(value, Value::Array(items) if items.iter().all(is_scalar))
                })
                .map(|(key, value)| (visible(key, false), cell_lines(value)))
                .collect();
            let key_width = rows.iter().map(|(key, _)| key.width()).max().unwrap_or(0);
            let value_width = rows
                .iter()
                .flat_map(|(_, lines)| lines.iter().map(|line| line.width()))
                .max()
                .unwrap_or(0);
            let inner = (key_width + value_width + 5).max(title.width() + 2);
            let value_width = inner - key_width - 5;
            out.push_str(&format!("{}\n", "-".repeat(inner + 2)));
            let left = (inner - title.width()) / 2;
            out.push_str(&format!(
                "|{}{}{}|\n",
                " ".repeat(left),
                title,
                " ".repeat(inner - title.width() - left)
            ));
            let border = format!(
                "+{}+{}+\n",
                "-".repeat(key_width + 2),
                "-".repeat(value_width + 2)
            );
            if rows.is_empty() {
                out.push_str(&format!("{}\n", "-".repeat(inner + 2)));
            } else {
                out.push_str(&border);
                for (key, lines) in &rows {
                    for (index, line) in lines.iter().enumerate() {
                        let key = if index == 0 { key.as_str() } else { "" };
                        out.push_str(&format!(
                            "| {} | {} |\n",
                            pad(key, key_width),
                            pad(line, value_width)
                        ));
                    }
                }
                out.push_str(&border);
            }
            for (key, value) in map.iter().filter(|(_, value)| match value {
                Value::Object(map) => !map.is_empty(),
                Value::Array(items) => !items.iter().all(is_scalar),
                _ => false,
            }) {
                table(key, value, out);
            }
        }
        Value::Array(items) if !items.iter().all(is_scalar) => {
            for item in items {
                table(title, item, out);
            }
        }
        value => {
            let lines = cell_lines(value);
            let width = lines
                .iter()
                .map(|line| line.width())
                .max()
                .unwrap_or(0)
                .max(title.width());
            out.push_str(&format!("{}\n", "-".repeat(width + 4)));
            out.push_str(&format!("| {} |\n", pad(title, width)));
            out.push_str(&format!("+{}+\n", "-".repeat(width + 2)));
            for line in lines {
                out.push_str(&format!("| {} |\n", pad(&line, width)));
            }
            out.push_str(&format!("+{}+\n", "-".repeat(width + 2)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_keeps_one_line_with_fixed_columns_per_record() {
        let mut out = String::new();
        for value in [
            json!({
                "LineNumber": 1,
                "ToolNames": ["Read", "Write"],
                "Usage": {"input_tokens": 3, "cache": {"hit": 1}},
                "Payload": {"Kind": "tool_use", "Kinds": ["tool_use", "tool_use"], "Chars": 5},
            }),
            json!({
                "LineNumber": 2,
                "ToolNames": [],
                "Usage": {},
                "Payload": {"Kind": "text", "Kinds": ["text"], "Chars": 0},
            }),
        ] {
            text(&value, &mut out);
        }
        assert_eq!(
            out,
            concat!(
                "1\tRead,Write\tinput_tokens=3,cache={\"hit\":1}\ttool_use\ttool_use,tool_use\t5\n",
                "2\tNone\tNone\ttext\ttext\t0\n",
            )
        );
    }

    #[test]
    fn table_omits_the_box_of_an_empty_nested_object() {
        let mut out = String::new();
        table(
            "InspectSession",
            &json!({"LineNumber": 1, "Usage": {}}),
            &mut out,
        );
        assert!(out.contains("LineNumber"));
        assert!(!out.contains("Usage"), "{out}");
    }

    #[test]
    fn json_is_one_line() {
        let value = json!({"LineNumber": 1, "EventType": "assistant"});
        assert_eq!(
            render_line("InspectSession", value.clone(), OutputFormat::Json).unwrap(),
            "{\"LineNumber\":1,\"EventType\":\"assistant\"}\n"
        );
        let mut buf = Vec::new();
        write_json_line(&mut buf, &value).unwrap();
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            "{\"LineNumber\":1,\"EventType\":\"assistant\"}\n"
        );
    }

    #[test]
    fn table_aligns_wide_characters() {
        let mut out = String::new();
        table(
            "InspectSession",
            &json!({"EventType": "本文\nab"}),
            &mut out,
        );
        let widths: Vec<usize> = out.lines().map(UnicodeWidthStr::width).collect();
        assert!(widths.windows(2).all(|pair| pair[0] == pair[1]), "{out}");
    }

    #[test]
    fn cell_lines_preserves_trailing_empty_array_elements() {
        assert_eq!(cell_lines(&json!(["a", ""])), vec!["a", ""]);
        assert_eq!(cell_lines(&json!([""])), vec![""]);
    }

    #[test]
    fn visible_escapes_bidi_line_separators_and_bom() {
        let tricky = "a\u{202E}b\u{2066}c\u{200E}d\u{061C}e\u{2028}f\u{2029}g\u{FEFF}h";
        for multiline in [false, true] {
            let escaped = visible(tricky, multiline);
            assert!(escaped.contains("\\u{202e}"));
            assert!(escaped.contains("\\u{2066}"));
            assert!(escaped.contains("\\u{200e}"));
            assert!(escaped.contains("\\u{61c}"));
            assert!(escaped.contains("\\u{2028}"));
            assert!(escaped.contains("\\u{2029}"));
            assert!(escaped.contains("\\u{feff}"));
            assert!(!escaped.chars().any(is_unsafe_terminal_char));
        }
    }
}
