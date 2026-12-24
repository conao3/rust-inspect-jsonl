use serde_json::Value;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::io::BufRead;

use crate::error::{Error, Result, other, target};
use crate::redact::Redactor;
use crate::session::{Inspector, Options, Summary};
use crate::timestamp::epoch_millis;

struct Source<R> {
    label: String,
    inspector: Inspector<R>,
    /// Latest time seen, so a source never overtakes itself.
    clock: i64,
    pending: Option<Value>,
}

impl<R: BufRead> Source<R> {
    fn advance(&mut self, redactor: &mut Option<Redactor>) -> Result<bool> {
        self.pending = None;
        let Some((line_number, value)) =
            self.inspector.next_value().map_err(|error| match error {
                Error::Target(message) => target(format!("{}: {message}", self.label)),
                error => error,
            })?
        else {
            return Ok(false);
        };
        let mut event = self.inspector.event(line_number, &value)?;
        if let Some(time) = event.timestamp.and_then(epoch_millis) {
            self.clock = self.clock.max(time);
        }
        if let Some(redactor) = redactor {
            redactor.apply(&mut event);
        }
        event.source = Some(self.label.clone());
        self.pending =
            Some(serde_json::to_value(&event).map_err(|error| other(error.to_string()))?);
        Ok(true)
    }
}

/// Emits the events of every log in time order while holding one event per log.
///
/// Events keep the order of their own log. One without a usable timestamp takes the
/// latest time already seen in its log, and ties follow the order of `logs`.
pub fn merge<R: BufRead>(
    logs: Vec<(String, R)>,
    options: &Options,
    mut redactor: Option<Redactor>,
    mut emit: impl FnMut(Value) -> Result<()>,
) -> Result<Vec<Summary>> {
    let mut sources: Vec<Source<R>> = logs
        .into_iter()
        .map(|(label, reader)| Source {
            label,
            inspector: Inspector::new(reader, options.clone()),
            clock: i64::MIN,
            pending: None,
        })
        .collect();
    let mut queue = BinaryHeap::new();
    for (index, source) in sources.iter_mut().enumerate() {
        if source.advance(&mut redactor)? {
            queue.push(Reverse((source.clock, index)));
        }
    }
    while let Some(Reverse((_, index))) = queue.pop() {
        let source = &mut sources[index];
        if let Some(event) = source.pending.take() {
            emit(event)?;
        }
        if source.advance(&mut redactor)? {
            queue.push(Reverse((source.clock, index)));
        }
    }
    Ok(sources
        .into_iter()
        .map(|source| {
            let mut summary = source.inspector.into_summary();
            summary.source = Some(source.label);
            summary
        })
        .collect())
}
