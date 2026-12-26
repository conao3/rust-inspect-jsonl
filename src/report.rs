use serde::Serialize;
use serde_json::{Map, Number, Value};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};

use crate::bounded::BoundedMap;
use crate::error::{Result, other};
use crate::session::{Event, PayloadInfo, ToolRole};
use crate::timestamp::epoch_millis;

const MAX_DISTINCT_NAMES: usize = 4096;
const MAX_TRACKED_USAGES: usize = 4096;
const OTHER: &str = "(other)";

/// Values in first-seen order; names beyond the limit share one `(other)` entry.
struct Tally<T> {
    index: HashMap<String, usize>,
    entries: Vec<(String, T)>,
}

impl<T: Default> Tally<T> {
    fn new() -> Self {
        Self {
            index: HashMap::new(),
            entries: Vec::new(),
        }
    }

    fn entry(&mut self, name: &str) -> &mut T {
        let name = if self.index.contains_key(name) || self.entries.len() < MAX_DISTINCT_NAMES {
            name
        } else {
            OTHER
        };
        let index = match self.index.get(name) {
            Some(index) => *index,
            None => {
                self.index.insert(name.to_owned(), self.entries.len());
                self.entries.push((name.to_owned(), T::default()));
                self.entries.len() - 1
            }
        };
        &mut self.entries[index].1
    }
}

fn counts(tally: Tally<u64>) -> Map<String, Value> {
    tally
        .entries
        .into_iter()
        .map(|(name, count)| (name, count.into()))
        .collect()
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct SessionReport {
    pub record: &'static str,
    pub first_timestamp: Option<Value>,
    pub last_timestamp: Option<Value>,
    pub duration_ms: Option<i64>,
    pub payload_chars: u64,
    pub dialects: Map<String, Value>,
    pub event_types: Map<String, Value>,
    pub tools: Vec<ToolReport>,
    pub usage_totals: Map<String, Value>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ToolReport {
    pub tool_name: String,
    pub call_count: u64,
    pub result_count: u64,
}

pub struct SessionTotals {
    first: Option<(i64, Value)>,
    last: Option<(i64, Value)>,
    payload_chars: u64,
    dialects: Tally<u64>,
    event_types: Tally<u64>,
    tools: Tally<(u64, u64)>,
    usage: Tally<u128>,
    counted: BoundedMap<Vec<(String, u64)>>,
}

impl Default for SessionTotals {
    fn default() -> Self {
        Self {
            first: None,
            last: None,
            payload_chars: 0,
            dialects: Tally::new(),
            event_types: Tally::new(),
            tools: Tally::new(),
            usage: Tally::new(),
            counted: BoundedMap::new(MAX_TRACKED_USAGES),
        }
    }
}

impl SessionTotals {
    pub fn add(&mut self, event: &Event<'_>) {
        if let Some((time, raw)) = event
            .timestamp
            .and_then(|raw| Some((epoch_millis(raw)?, raw)))
        {
            if self.first.as_ref().is_none_or(|(first, _)| time < *first) {
                self.first = Some((time, raw.clone()));
            }
            if self.last.as_ref().is_none_or(|(last, _)| time > *last) {
                self.last = Some((time, raw.clone()));
            }
        }
        self.payload_chars += event.payload.chars as u64;
        *self.dialects.entry(event.dialect.as_str()) += 1;
        *self
            .event_types
            .entry(event.event_type.unwrap_or("unknown")) += 1;
        for tool in &event.tool_uses {
            let (calls, results) = self.tools.entry(&tool.name);
            match tool.role {
                ToolRole::Call => *calls += 1,
                ToolRole::Result => *results += 1,
                ToolRole::Mention => {}
            }
        }
        self.add_usage(event);
    }

    fn add_usage(&mut self, event: &Event<'_>) {
        let usage: Vec<(String, u64)> = event
            .usage
            .iter()
            .filter_map(|(key, value)| Some((key.clone(), value.as_u64()?)))
            .collect();
        if usage.is_empty() {
            return;
        }
        for (key, value) in &usage {
            *self.usage.entry(key) += u128::from(*value);
        }
        // One request can span several records that repeat its usage. Keep the last.
        if let Some(replaced) = event
            .usage_id
            .as_ref()
            .and_then(|id| self.counted.insert(id, usage))
        {
            for (key, value) in replaced {
                *self.usage.entry(&key) -= u128::from(value);
            }
        }
    }

    pub fn finish(self) -> SessionReport {
        let duration_ms = self
            .first
            .as_ref()
            .zip(self.last.as_ref())
            .map(|((first, _), (last, _))| last - first);
        SessionReport {
            record: "session",
            first_timestamp: self.first.map(|(_, raw)| raw),
            last_timestamp: self.last.map(|(_, raw)| raw),
            duration_ms,
            payload_chars: self.payload_chars,
            dialects: counts(self.dialects),
            event_types: counts(self.event_types),
            tools: self
                .tools
                .entries
                .into_iter()
                .map(|(tool_name, (call_count, result_count))| ToolReport {
                    tool_name,
                    call_count,
                    result_count,
                })
                .collect(),
            usage_totals: self
                .usage
                .entries
                .into_iter()
                .map(|(key, total)| (key, u64::try_from(total).unwrap_or(u64::MAX).into()))
                .collect(),
        }
    }
}

/// Best first: the highest score, then the earliest arrival.
type RankKey = (Reverse<u64>, u64);

struct Ranked {
    id: Option<String>,
    record: Map<String, Value>,
}

/// Keeps the highest scores; equal scores stay in log order.
pub struct TopList {
    limit: usize,
    arrivals: u64,
    items: BTreeMap<RankKey, Ranked>,
    /// Keys of the retained items that have an ID.
    keys: HashMap<String, RankKey>,
}

impl TopList {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            arrivals: 0,
            items: BTreeMap::new(),
            keys: HashMap::new(),
        }
    }

    /// Ranks `record`, keeping only the best entry among those sharing an `id`.
    pub fn offer<T: Serialize>(&mut self, score: u64, id: Option<&str>, record: &T) -> Result<()> {
        let key = (Reverse(score), self.arrivals);
        if self.items.len() >= self.limit
            && self
                .items
                .last_key_value()
                .is_none_or(|(last, _)| *last < key)
        {
            return Ok(());
        }
        let existing = id.and_then(|id| self.keys.get(id)).copied();
        if existing.is_some_and(|existing| existing < key) {
            return Ok(());
        }
        let record = match serde_json::to_value(record) {
            Ok(Value::Object(map)) => map,
            Ok(_) => return Err(other("a ranked record must be an object")),
            Err(error) => return Err(other(error.to_string())),
        };
        if let Some(existing) = existing {
            self.items.remove(&existing);
        }
        if let Some(id) = id {
            self.keys.insert(id.to_owned(), key);
        }
        let id = id.map(str::to_owned);
        self.items.insert(key, Ranked { id, record });
        self.arrivals += 1;
        if self.items.len() > self.limit {
            let evicted = self.items.pop_last().and_then(|(_, item)| item.id);
            if let Some(id) = evicted {
                self.keys.remove(&id);
            }
        }
        Ok(())
    }

    /// Returns the records from the best down, with `Rank` after the `Record` field.
    pub fn finish(self) -> impl Iterator<Item = Value> {
        self.items.into_values().enumerate().map(|(index, item)| {
            let mut ranked = Map::new();
            for (key, value) in item.record {
                let is_record = key == "Record";
                ranked.insert(key, value);
                if is_record {
                    ranked.insert("Rank".to_owned(), Value::Number(Number::from(index + 1)));
                }
            }
            Value::Object(ranked)
        })
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct PayloadEntry<'a> {
    pub record: &'static str,
    pub line_number: u64,
    pub timestamp: Option<&'a Value>,
    pub event_type: Option<&'a str>,
    pub tool_name: Option<&'a str>,
    pub payload: &'a PayloadInfo<'a>,
}

impl<'a> PayloadEntry<'a> {
    pub fn new(event: &'a Event<'a>) -> Self {
        Self {
            record: "payload",
            line_number: event.line_number,
            timestamp: event.timestamp,
            event_type: event.event_type,
            tool_name: event.tool_name.as_deref(),
            payload: &event.payload,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct TimelineEntry<'a> {
    pub record: &'static str,
    pub line_number: u64,
    pub timestamp: Option<&'a Value>,
    pub elapsed_ms: Option<i64>,
    pub delta_ms: Option<i64>,
    pub event_type: Option<&'a str>,
    pub tool_name: Option<&'a str>,
    pub kind: &'a str,
    pub chars: usize,
}

#[derive(Debug, Default)]
pub struct Timeline {
    first: Option<i64>,
    previous: Option<i64>,
}

impl Timeline {
    pub fn entry<'a>(&mut self, event: &'a Event<'a>) -> TimelineEntry<'a> {
        let time = event.timestamp.and_then(epoch_millis);
        self.first = self.first.or(time);
        let entry = TimelineEntry {
            record: "timeline",
            line_number: event.line_number,
            timestamp: event.timestamp,
            elapsed_ms: time.zip(self.first).map(|(time, first)| time - first),
            delta_ms: time.zip(self.previous).map(|(time, last)| time - last),
            event_type: event.event_type,
            tool_name: event.tool_name.as_deref(),
            kind: event.payload.kind,
            chars: event.payload.chars,
        };
        self.previous = time.or(self.previous);
        entry
    }
}
