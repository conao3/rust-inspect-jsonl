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
        OutputFormat::Text => text(&value, None, &mut out),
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

fn line(label: Option<&str>, values: Vec<String>, out: &mut String) {
    let mut fields = Vec::new();
    if let Some(label) = label {
        fields.push(visible(&label.to_uppercase(), false));
    }
    fields.extend(values.iter().map(|value| visible(value, false)));
    out.push_str(&fields.join("\t"));
    out.push('\n');
}

fn text(value: &Value, label: Option<&str>, out: &mut String) {
    match value {
        Value::Object(map) => {
            let scalars: Vec<String> = map
                .values()
                .filter(|value| is_scalar(value))
                .map(scalar)
                .collect();
            if !scalars.is_empty() {
                line(label, scalars, out);
            }
            for (key, value) in map.iter().filter(|(_, value)| !is_scalar(value)) {
                text(value, Some(key), out);
            }
        }
        Value::Array(items) if items.iter().all(is_scalar) => {
            if !items.is_empty() {
                line(label, items.iter().map(scalar).collect(), out);
            }
        }
        Value::Array(items) => {
            for item in items {
                text(item, label, out);
            }
        }
        value => line(label, vec![scalar(value)], out),
    }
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
                Value::Object(_) => true,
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
    fn text_puts_scalars_on_one_line_and_lists_under_their_key() {
        let value = json!({
            "LineNumber": 1,
            "EventType": "assistant",
            "SkippedLines": [{"LineNumber": 2, "Error": "eof"}],
            "UsageKeys": ["input_tokens", "output_tokens"],
        });
        let mut out = String::new();
        text(&value, None, &mut out);
        assert_eq!(
            out,
            "1\tassistant\nSKIPPEDLINES\t2\teof\nUSAGEKEYS\tinput_tokens\toutput_tokens\n"
        );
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
