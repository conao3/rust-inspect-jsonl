use std::collections::{BTreeMap, HashMap};

/// A string-keyed map that evicts its least recently used entry beyond `capacity`.
#[derive(Debug)]
pub struct BoundedMap<V> {
    capacity: usize,
    clock: u64,
    entries: HashMap<String, (u64, V)>,
    order: BTreeMap<u64, String>,
}

impl<V> BoundedMap<V> {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            clock: 0,
            entries: HashMap::new(),
            order: BTreeMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the value and marks the key as most recently used.
    pub fn get(&mut self, key: &str) -> Option<&V> {
        let (stamp, value) = self.entries.get_mut(key)?;
        let owned_key = self.order.remove(stamp)?;
        self.clock += 1;
        *stamp = self.clock;
        self.order.insert(self.clock, owned_key);
        Some(value)
    }

    /// Stores the value as most recently used and returns the one it replaces.
    pub fn insert(&mut self, key: &str, value: V) -> Option<V> {
        let previous = self.remove(key);
        self.clock += 1;
        self.entries.insert(key.to_owned(), (self.clock, value));
        self.order.insert(self.clock, key.to_owned());
        while self.entries.len() > self.capacity {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        previous
    }

    pub fn remove(&mut self, key: &str) -> Option<V> {
        let (stamp, value) = self.entries.remove(key)?;
        self.order.remove(&stamp);
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn least_recently_used_tool_call_is_evicted_first() {
        let mut calls = BoundedMap::new(2);
        calls.insert("toolu-1", "Read");
        calls.insert("toolu-2", "Write");
        assert_eq!(calls.get("toolu-1"), Some(&"Read"));
        calls.insert("toolu-3", "Edit");
        assert_eq!(calls.get("toolu-2"), None);
        assert_eq!(calls.get("toolu-1"), Some(&"Read"));
        assert_eq!(calls.insert("toolu-3", "Bash"), Some("Edit"));
        assert_eq!(calls.remove("toolu-3"), Some("Bash"));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls.order.len(), 1);
    }
}
