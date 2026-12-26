//! Bounded, single-log session export and wall-clock tool profiling.
use crate::bounded::BoundedMap;
use crate::error::Result;
use crate::redact::Redactor;
use crate::session::{
    Dialect, Event, Inspector, MAX_TRACKED_TEXT_BYTES, Options, SCHEMA_VERSION, Summary, ToolRole,
};
use crate::timestamp::epoch_millis;
use serde::{Serialize, Serializer};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::BufRead;

const MAX_CALLS: usize = 16_384;
const MAX_USAGES: usize = 4096;
const MAX_TURNS: usize = 4096;
const TOKEN_KEYS: [&str; 6] = [
    "input_tokens",
    "output_tokens",
    "cached_input_tokens",
    "cache_read_input_tokens",
    "cache_creation_input_tokens",
    "reasoning_output_tokens",
];
type Usage = BTreeMap<&'static str, u128>;

/// JSON values hold at most `u64::MAX`, so larger totals are written as that.
fn saturated<S: Serializer>(usage: &Usage, serializer: S) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_map(
        usage
            .iter()
            .map(|(key, total)| (key, u64::try_from(*total).unwrap_or(u64::MAX))),
    )
}

#[derive(Default, Serialize)]
#[serde(rename_all = "PascalCase")]
struct Timing {
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    duration_ms: Option<i64>,
    peak_concurrency: usize,
    tool_wait_ms: i64,
    parallel_ms: i64,
    idle_ms: Option<i64>,
    longest_idle_ms: Option<i64>,
}

impl Timing {
    fn observe(&mut self, time: Option<i64>) {
        if let Some(t) = time {
            self.start_ms = Some(self.start_ms.map_or(t, |start| start.min(t)));
            self.end_ms = Some(self.end_ms.map_or(t, |end| end.max(t)));
        }
    }

    fn measure(&mut self, calls: &[Call]) {
        let (Some(start), Some(end)) = (self.start_ms, self.end_ms) else {
            return;
        };
        self.duration_ms = Some(end - start);
        let mut edges = Vec::new();
        for call in calls {
            if let (Some(a), Some(b)) = (call.start_ms, call.end_ms) {
                if b > a {
                    // End before start at a shared boundary: intervals are half-open.
                    edges.extend([(a, true), (b, false)]);
                }
            }
        }
        edges.sort_unstable();
        let mut active = 0;
        let mut last = start;
        let mut longest = 0;
        for (time, opening) in edges {
            if active == 0 {
                longest = longest.max(time - last);
            } else {
                self.tool_wait_ms += time - last;
                if active > 1 {
                    self.parallel_ms += time - last;
                }
            }
            if opening {
                active += 1;
                self.peak_concurrency = self.peak_concurrency.max(active);
            } else {
                active -= 1;
            }
            last = time;
        }
        self.idle_ms = Some(end - start - self.tool_wait_ms);
        self.longest_idle_ms = Some(longest.max(end - last));
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Call {
    turn: usize,
    call_id: Option<String>,
    tool_name: String,
    call_line: u64,
    result_line: Option<u64>,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    duration_ms: Option<i64>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "PascalCase")]
struct Turn {
    turn: usize,
    timing: Timing,
    #[serde(serialize_with = "saturated")]
    usage: Usage,
    call_count: usize,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "PascalCase")]
struct Session {
    session_id: Option<String>,
    agent_id: Option<String>,
    parent_session_id: Option<String>,
    dialect: Option<Dialect>,
    timing: Timing,
    #[serde(serialize_with = "saturated")]
    usage: Usage,
    call_count: usize,
    untimed_calls: usize,
    truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Normalized {
    record: &'static str,
    schema_version: u32,
    session: Session,
    turns: Vec<Turn>,
    tool_calls: Vec<Call>,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Profile<'a> {
    record: &'static str,
    schema_version: u32,
    session: &'a Session,
    turns: &'a [Turn],
    longest_calls: Vec<&'a Call>,
}

impl Normalized {
    pub fn profile(&self) -> Profile<'_> {
        let mut longest_calls: Vec<_> = self
            .tool_calls
            .iter()
            .filter(|c| c.duration_ms.is_some())
            .collect();
        longest_calls.sort_by_key(|c| std::cmp::Reverse(c.duration_ms));
        longest_calls.truncate(10);
        Profile {
            record: "profile",
            schema_version: SCHEMA_VERSION,
            session: &self.session,
            turns: &self.turns,
            longest_calls,
        }
    }
}

fn metadata(value: Option<&str>, session: &mut Session) -> Option<String> {
    let text = value?;
    if text.len() > MAX_TRACKED_TEXT_BYTES {
        session.truncated = true;
        return None;
    }
    Some(text.to_owned())
}

struct Analyzer {
    session: Session,
    turns: Vec<Turn>,
    calls: Vec<Call>,
    pending: BoundedMap<usize>,
    counted: BoundedMap<(usize, Usage)>,
    awaiting_prompt: bool,
    turns_full: bool,
}

impl Analyzer {
    fn add_usage(&mut self, event: &Event<'_>, index: usize) {
        let usage: Usage = TOKEN_KEYS
            .into_iter()
            .filter_map(|key| Some((key, u128::from(event.usage.get(key)?.as_u64()?))))
            .collect();
        if usage.is_empty() {
            return;
        }
        if let Some(id) = event.usage_id.as_deref() {
            if self.counted.len() == MAX_USAGES && self.counted.get(id).is_none() {
                self.session.truncated = true;
            }
            if let Some((previous, old)) = self.counted.insert(id, (index, usage.clone())) {
                for (key, n) in old {
                    *self.turns[previous].usage.entry(key).or_default() -= n;
                }
            }
        }
        for (key, n) in usage {
            *self.turns[index].usage.entry(key).or_default() += n;
        }
    }

    fn observe(&mut self, raw: &Value, event: Event<'_>, redact: bool) {
        let time = event.timestamp.and_then(epoch_millis);
        let session = &mut self.session;
        session.timing.observe(time);
        if event.dialect != Dialect::Unknown {
            session.dialect.get_or_insert(event.dialect);
        }
        let payload = raw.get("payload").unwrap_or(raw);
        let meta = raw["type"] == "session_meta";
        if !redact {
            if session.session_id.is_none() {
                let id = if meta {
                    &payload["id"]
                } else {
                    &raw["sessionId"]
                };
                session.session_id = metadata(id.as_str(), session);
                // Later metadata may describe another session or omit the parent.
                if meta && session.session_id.is_some() {
                    session.parent_session_id = metadata(
                        payload
                            .pointer("/source/subagent/thread_spawn/parent_thread_id")
                            .and_then(Value::as_str),
                        session,
                    );
                }
            }
            if session.agent_id.is_none() {
                session.agent_id = metadata(
                    raw["agentId"]
                        .as_str()
                        .or_else(|| payload["agent_id"].as_str())
                        .or_else(|| {
                            payload
                                .pointer("/source/subagent/thread_spawn/agent_nickname")
                                .and_then(Value::as_str)
                        }),
                    session,
                );
            }
        }
        if meta || self.turns_full || event.event_type == Some("turn_context") {
            return;
        }

        let kind = payload["type"].as_str();
        if kind == Some("message")
            && matches!(payload["role"].as_str(), Some("developer" | "system"))
        {
            return;
        }
        let task = kind == Some("task_started");
        let codex_prompt =
            kind == Some("user_message") || (kind == Some("message") && payload["role"] == "user");
        let claude_prompt = (event.event_type == Some("user") || raw["message"]["role"] == "user")
            && !event
                .payload
                .kinds
                .iter()
                .any(|k| *k == "tool_result" || k.ends_with("_tool_result"));
        let new_turn = task || claude_prompt || (codex_prompt && !self.awaiting_prompt);
        // Codex may echo the same prompt as a message and an event_msg.
        self.awaiting_prompt = task || codex_prompt;
        // Ignore setup records before the first prompt or observable work.
        if self.turns.is_empty()
            && !new_turn
            && event.tool_uses.is_empty()
            && event.usage.is_empty()
            && event.event_type != Some("assistant")
            && payload["role"] != "assistant"
            && kind != Some("reasoning")
        {
            return;
        }
        if self.turns.is_empty() || new_turn {
            if self.turns.len() == MAX_TURNS {
                session.truncated = true;
                self.turns_full = true;
                return;
            }
            self.turns.push(Turn {
                turn: self.turns.len() + 1,
                ..Turn::default()
            });
        }
        let index = self.turns.len() - 1;
        self.turns[index].timing.observe(time);
        for tool in &event.tool_uses {
            let key = tool
                .id
                .as_ref()
                .map(|id| format!("{}:{id}", event.dialect.as_str()));
            match tool.role {
                ToolRole::Mention => {}
                ToolRole::Call => {
                    if self.calls.len() == MAX_CALLS {
                        session.truncated = true;
                        continue;
                    }
                    if let Some(id) = &key {
                        self.pending.insert(id, self.calls.len());
                    }
                    let tool_name =
                        metadata(Some(&tool.name), session).unwrap_or_else(|| "(other)".into());
                    self.calls.push(Call {
                        turn: index + 1,
                        call_id: if redact { None } else { tool.id.clone() },
                        tool_name,
                        call_line: event.line_number,
                        result_line: None,
                        start_ms: time,
                        end_ms: None,
                        duration_ms: None,
                    });
                    self.turns[index].call_count += 1;
                }
                ToolRole::Result => {
                    if let Some(i) = key.as_ref().and_then(|id| self.pending.remove(id)) {
                        let call = &mut self.calls[i];
                        call.result_line = Some(event.line_number);
                        call.end_ms = time;
                        call.duration_ms = time
                            .zip(call.start_ms)
                            .and_then(|(end, start)| (end >= start).then_some(end - start));
                        self.turns[call.turn - 1].timing.observe(time);
                    }
                }
            }
        }
        self.add_usage(&event, index);
    }

    fn finish(mut self) -> Normalized {
        let mut offset = 0;
        for turn in &mut self.turns {
            turn.timing
                .measure(&self.calls[offset..offset + turn.call_count]);
            offset += turn.call_count;
            for (&key, n) in &turn.usage {
                *self.session.usage.entry(key).or_default() += n;
            }
        }
        self.session.timing.measure(&self.calls);
        self.session.call_count = self.calls.len();
        self.session.untimed_calls = self
            .calls
            .iter()
            .filter(|c| c.duration_ms.is_none())
            .count();
        Normalized {
            record: "normalized",
            schema_version: SCHEMA_VERSION,
            session: self.session,
            turns: self.turns,
            tool_calls: self.calls,
        }
    }
}

pub fn analyze(
    reader: impl BufRead,
    options: &Options,
    mut redactor: Option<Redactor>,
) -> Result<(Normalized, Summary)> {
    let mut inspector = Inspector::new(reader, options.clone());
    let mut analyzer = Analyzer {
        session: Session::default(),
        turns: Vec::new(),
        calls: Vec::new(),
        pending: BoundedMap::new(MAX_CALLS),
        counted: BoundedMap::new(MAX_USAGES),
        awaiting_prompt: false,
        turns_full: false,
    };
    while let Some((line, raw)) = inspector.next_value()? {
        let mut event = inspector.event(line, &raw)?;
        if let Some(redactor) = &mut redactor {
            redactor.apply(&mut event);
        }
        analyzer.observe(&raw, event, redactor.is_some());
    }
    Ok((analyzer.finish(), inspector.into_summary()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(log: &str) -> Normalized {
        analyze(log.as_bytes(), &Options::default(), None)
            .unwrap()
            .0
    }

    #[test]
    fn claude_parallel_blocks_and_repeated_usage() {
        let report = parse(
            r#"
{"type":"user","sessionId":"s","agentId":"worker","timestamp":0,"message":{"content":"start"}}
{"type":"assistant","timestamp":1,"message":{"id":"m","usage":{"input_tokens":12},"content":[{"type":"tool_use","name":"Read","id":"a"},{"type":"tool_use","name":"Read","id":"b"}]}}
{"type":"assistant","timestamp":2,"message":{"id":"m","usage":{"input_tokens":12,"output_tokens":3}}}
{"type":"user","timestamp":3,"message":{"content":[{"type":"tool_result","tool_use_id":"b"}]}}
{"type":"user","timestamp":5,"message":{"content":[{"type":"tool_result","tool_use_id":"a"}]}}
{"type":"assistant","timestamp":7}
{"type":"user","timestamp":10}
{"type":"assistant","timestamp":11}
"#,
        );
        assert_eq!(report.turns.len(), 2);
        let first = &report.turns[0];
        assert_eq!(first.timing.duration_ms, Some(7000));
        assert_eq!(first.timing.idle_ms, Some(3000));
        assert_eq!(first.timing.peak_concurrency, 2);
        assert_eq!(first.timing.parallel_ms, 2000);
        assert_eq!(first.timing.tool_wait_ms, 4000);
        assert_eq!(report.session.timing.longest_idle_ms, Some(6000));
        assert_eq!(report.tool_calls[1].duration_ms, Some(2000));
        assert_eq!(report.session.usage["input_tokens"], 12);
        assert_eq!(first.usage["output_tokens"], 3);
        assert_eq!(report.session.agent_id.as_deref(), Some("worker"));
    }

    #[test]
    fn codex_prompt_echo_touching_calls_and_usage() {
        let report = parse(
            r#"
{"type":"session_meta","timestamp":0,"payload":{"id":"s","source":{"subagent":{"thread_spawn":{"parent_thread_id":"root"}}}}}
{"type":"turn_context","timestamp":1,"payload":{}}
{"type":"event_msg","timestamp":2,"payload":{"type":"task_started"}}
{"type":"response_item","timestamp":2,"payload":{"type":"message","role":"developer"}}
{"type":"response_item","timestamp":3,"payload":{"type":"message","role":"user"}}
{"type":"event_msg","timestamp":3,"payload":{"type":"user_message"}}
{"type":"response_item","timestamp":4,"payload":{"type":"function_call","call_id":"a","name":"read"}}
{"type":"response_item","timestamp":5,"payload":{"type":"function_call_output","call_id":"a"}}
{"type":"response_item","timestamp":5,"payload":{"type":"custom_tool_call","call_id":"b","name":"edit"}}
{"type":"response_item","timestamp":8,"payload":{"type":"custom_tool_call_output","call_id":"b"}}
{"type":"event_msg","timestamp":9,"payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":20},"last_token_usage":{"input_tokens":7}}}}
{"type":"event_msg","timestamp":9,"payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":20},"last_token_usage":{"input_tokens":7}}}}
{"type":"event_msg","timestamp":10,"payload":{"type":"task_started"}}
"#,
        );
        assert_eq!(report.session.parent_session_id.as_deref(), Some("root"));
        assert_eq!(report.turns.len(), 2);
        assert_eq!(report.turns[0].timing.duration_ms, Some(7000));
        assert_eq!(report.session.timing.peak_concurrency, 1);
        assert_eq!(report.session.timing.tool_wait_ms, 4000);
        assert_eq!(report.session.usage["input_tokens"], 7);
        assert_eq!(report.profile().longest_calls[0].tool_name, "edit");
    }

    #[test]
    fn parent_session_comes_from_the_record_that_names_the_session() {
        let child = r#"{"type":"session_meta","payload":{"id":"child","source":{"subagent":{"thread_spawn":{"parent_thread_id":"root"}}}}}"#;
        let plain = r#"{"type":"session_meta","payload":{"id":"plain"}}"#;
        let session = parse(&format!("{child}\n{plain}")).session;
        assert_eq!(session.session_id.as_deref(), Some("child"));
        assert_eq!(session.parent_session_id.as_deref(), Some("root"));
        let session = parse(&format!("{plain}\n{child}")).session;
        assert_eq!(session.session_id.as_deref(), Some("plain"));
        assert_eq!(session.parent_session_id, None);
    }

    #[test]
    fn missing_reversed_and_duplicate_results_do_not_inflate_wait() {
        let report = parse(
            r#"
{"type":"local_shell_call","id":"a","timestamp":3}
{"type":"local_shell_call_output","id":"a","timestamp":2}
{"type":"local_shell_call_output","id":"a","timestamp":8}
{"type":"local_shell_call","id":"b"}
{"type":"local_shell_call_output","id":"b","timestamp":9}
{"type":"local_shell_call","id":"c","timestamp":10}
"#,
        );
        assert_eq!(report.session.untimed_calls, 3);
        assert_eq!(report.session.timing.tool_wait_ms, 0);
        assert_eq!(report.tool_calls[0].end_ms, Some(2000));
        assert!(report.profile().longest_calls.is_empty());
        assert_eq!(parse("").session.timing.idle_ms, None);
    }

    #[test]
    fn turn_overflow_does_not_append_to_last_retained_turn() {
        let mut log = "{\"type\":\"user\",\"timestamp\":1}\n".repeat(MAX_TURNS + 1);
        log.push_str(r#"{"type":"assistant","timestamp":2}"#);
        let report = parse(&log);
        assert!(report.session.truncated);
        assert_eq!(report.turns.len(), MAX_TURNS);
        assert_eq!(report.turns.last().unwrap().timing.end_ms, Some(1000));
    }
}
