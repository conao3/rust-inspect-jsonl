use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashMap;

use crate::session::Event;

const MAX_PSEUDONYMS: usize = 4096;
const REDACTED: &str = "[REDACTED]";

/// Replaces log-supplied names with pseudonyms that stay stable within one run.
#[derive(Debug, Default)]
pub struct Redactor {
    tools: HashMap<String, usize>,
}

impl Redactor {
    pub fn apply(&mut self, event: &mut Event<'_>) {
        for name in event
            .tool_name
            .iter_mut()
            .chain(&mut event.tool_names)
            .chain(event.tool_uses.iter_mut().map(|tool| &mut tool.name))
        {
            *name = self.tool(name);
        }
        if event.usage.values().any(contains_string) {
            let mut usage = event.usage.clone().into_owned();
            usage.values_mut().for_each(redact_strings);
            event.usage = Cow::Owned(usage);
        }
    }

    fn tool(&mut self, name: &str) -> String {
        let next = self.tools.len() + 1;
        match self.tools.get(name) {
            Some(number) => format!("tool-{number}"),
            None if next > MAX_PSEUDONYMS => "tool-other".to_owned(),
            None => {
                self.tools.insert(name.to_owned(), next);
                format!("tool-{next}")
            }
        }
    }
}

fn contains_string(value: &Value) -> bool {
    match value {
        Value::String(_) => true,
        Value::Array(items) => items.iter().any(contains_string),
        Value::Object(map) => map.values().any(contains_string),
        _ => false,
    }
}

fn redact_strings(value: &mut Value) {
    match value {
        Value::String(text) => *text = REDACTED.to_owned(),
        Value::Array(items) => items.iter_mut().for_each(redact_strings),
        Value::Object(map) => map.values_mut().for_each(redact_strings),
        _ => {}
    }
}
