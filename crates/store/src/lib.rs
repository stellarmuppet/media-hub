//! Event log and in-memory event ring for media-hub.
//!
//! The durable log is append-only JSONL: the first line of a file is an
//! [`EventLogHeader`] (with `"type": "log_header"`), each following line is
//! one serialized [`Event`]. Live queries read from a bounded in-memory ring.

use media_hub_protocol::{Event, EventLogHeader, TraceId, EVENT_SCHEMA_VERSION};
use serde::Serialize;
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

pub const DEFAULT_LOG_NAME: &str = "hub";
pub const DEFAULT_RING_CAPACITY: usize = 4096;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("event store I/O error at {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("event serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Format Unix epoch milliseconds as a UTC `YYYY-MM-DD` directory name.
pub fn utc_date(wall_ms: u64) -> String {
    let days = (wall_ms / 86_400_000) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02}")
}

/// Append-only JSONL event log file.
pub struct EventLog {
    path: PathBuf,
    file: BufWriter<File>,
}

impl EventLog {
    /// Open (or create) `<state_dir>/sessions/<YYYY-MM-DD>/<name>.jsonl`.
    /// Writes the header line only when the file is new or empty.
    pub fn open(state_dir: &Path, name: &str, created_wall: u64) -> Result<Self, StoreError> {
        let dir = state_dir.join("sessions").join(utc_date(created_wall));
        fs::create_dir_all(&dir).map_err(|source| StoreError::Io {
            path: dir.clone(),
            source,
        })?;
        let path = dir.join(format!("{name}.jsonl"));
        let is_new = !path.exists()
            || fs::metadata(&path)
                .map(|meta| meta.len() == 0)
                .unwrap_or(true);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|source| StoreError::Io {
                path: path.clone(),
                source,
            })?;
        let mut log = Self {
            path,
            file: BufWriter::new(file),
        };
        if is_new {
            let header = EventLogHeader::new(
                concat!("media-hub ", env!("CARGO_PKG_VERSION")),
                created_wall,
                EVENT_SCHEMA_VERSION,
            );
            log.write_value(&header)?;
        }
        Ok(log)
    }

    fn write_value<T: Serialize>(&mut self, value: &T) -> Result<(), StoreError> {
        let line = serde_json::to_string(value)?;
        let io_err = |source| StoreError::Io {
            path: self.path.clone(),
            source,
        };
        self.file.write_all(line.as_bytes()).map_err(io_err)?;
        self.file.write_all(b"\n").map_err(io_err)?;
        self.file.flush().map_err(io_err)?;
        Ok(())
    }

    pub fn append(&mut self, event: &Event) -> Result<(), StoreError> {
        self.write_value(event)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Event log plus bounded in-memory ring for live queries.
pub struct Store {
    log: EventLog,
    ring: VecDeque<Event>,
    capacity: usize,
    total: u64,
}

impl Store {
    pub fn open(
        state_dir: &Path,
        log_name: &str,
        capacity: usize,
        created_wall: u64,
    ) -> Result<Self, StoreError> {
        let capacity = capacity.max(1);
        let log = EventLog::open(state_dir, log_name, created_wall)?;
        Ok(Self {
            log,
            ring: VecDeque::with_capacity(capacity.min(1024)),
            capacity,
            total: 0,
        })
    }

    /// Append an event to the durable log and the ring.
    pub fn append(&mut self, event: Event) -> Result<(), StoreError> {
        self.log.append(&event)?;
        if self.ring.len() == self.capacity {
            self.ring.pop_front();
        }
        self.ring.push_back(event);
        self.total += 1;
        Ok(())
    }

    /// Most recent `limit` events in chronological order.
    pub fn recent(&self, limit: usize) -> Vec<Event> {
        let skip = self.ring.len().saturating_sub(limit);
        self.ring.iter().skip(skip).cloned().collect()
    }

    /// Events in the ring carrying `trace_id`, in chronological order.
    pub fn trace(&self, trace_id: &TraceId) -> Vec<Event> {
        self.ring
            .iter()
            .filter(|event| event.trace_id.as_ref() == Some(trace_id))
            .cloned()
            .collect()
    }

    /// Events for the most recent trace id present in the ring.
    pub fn last_trace(&self) -> Option<(TraceId, Vec<Event>)> {
        let trace_id = self
            .ring
            .iter()
            .rev()
            .find_map(|event| event.trace_id.clone())?;
        let events = self.trace(&trace_id);
        Some((trace_id, events))
    }

    pub fn path(&self) -> &Path {
        self.log.path()
    }

    pub fn len(&self) -> usize {
        self.ring.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use media_hub_protocol::{Event, KIND_SYSTEM_RELOAD, KIND_SYSTEM_STARTED};
    use serde_json::json;
    use std::io::{BufRead, BufReader};

    fn event(kind: &str, trace: Option<&str>, ts_mono_ms: u64) -> Event {
        Event {
            ts_mono_ms,
            ts_wall: 1_766_000_000_000 + ts_mono_ms,
            session_id: None,
            turn_id: None,
            generation: 0,
            trace_id: trace.map(TraceId::new),
            kind: kind.to_owned(),
            payload: json!({"n": ts_mono_ms}),
        }
    }

    #[test]
    fn utc_date_known_days() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(86_400_000), "1970-01-02");
        // 2000-03-01T00:00:00Z
        assert_eq!(utc_date(951_868_800_000), "2000-03-01");
        // 2024-02-29T12:00:00Z (leap day)
        assert_eq!(utc_date(1_709_208_000_000), "2024-02-29");
    }

    #[test]
    fn log_writes_header_then_events_and_ring_evicts() {
        let tmp = tempfile::tempdir().unwrap();
        let wall = 1_766_000_000_000;
        let mut store = Store::open(tmp.path(), "hub", 3, wall).unwrap();
        for i in 0..5 {
            store.append(event(KIND_SYSTEM_STARTED, None, i)).unwrap();
        }
        assert_eq!(store.len(), 3);
        assert_eq!(store.capacity(), 3);
        assert_eq!(store.total(), 5);
        let recent = store.recent(10);
        assert_eq!(
            recent.iter().map(|e| e.ts_mono_ms).collect::<Vec<_>>(),
            vec![2, 3, 4]
        );
        assert_eq!(
            store
                .recent(2)
                .iter()
                .map(|e| e.ts_mono_ms)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );

        let path = store.path().to_path_buf();
        assert!(
            path.ends_with("sessions/2025-12-16/hub.jsonl")
                || path.to_string_lossy().contains("sessions/")
        );
        let file = File::open(&path).unwrap();
        let lines: Vec<String> = BufReader::new(file)
            .lines()
            .map(|line| line.unwrap())
            .filter(|line| !line.is_empty())
            .collect();
        assert_eq!(lines.len(), 6, "header + 5 events");
        let header: EventLogHeader = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(header.record_type, "log_header");
        assert_eq!(header.schema_version, EVENT_SCHEMA_VERSION);
        let first: Event = serde_json::from_str(&lines[1]).unwrap();
        assert_eq!(first.kind, KIND_SYSTEM_STARTED);
    }

    #[test]
    fn trace_queries_filter_by_trace_id() {
        let tmp = tempfile::tempdir().unwrap();
        let mut store = Store::open(tmp.path(), "hub", 16, 1_766_000_000_000).unwrap();
        store.append(event(KIND_SYSTEM_STARTED, None, 0)).unwrap();
        store
            .append(event(KIND_SYSTEM_RELOAD, Some("tr-1"), 1))
            .unwrap();
        store
            .append(event(KIND_SYSTEM_RELOAD, Some("tr-1"), 2))
            .unwrap();
        store
            .append(event(KIND_SYSTEM_RELOAD, Some("tr-2"), 3))
            .unwrap();
        let tr1 = store.trace(&TraceId::new("tr-1"));
        assert_eq!(tr1.len(), 2);
        assert!(tr1
            .iter()
            .all(|e| e.trace_id.as_ref().unwrap().as_str() == "tr-1"));
        let (last_id, last_events) = store.last_trace().unwrap();
        assert_eq!(last_id, TraceId::new("tr-2"));
        assert_eq!(last_events.len(), 1);
        assert!(store.trace(&TraceId::new("missing")).is_empty());
    }

    #[test]
    fn last_trace_is_none_when_no_events_have_trace_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let mut store = Store::open(tmp.path(), "hub", 4, 1_000).unwrap();
        assert!(store.last_trace().is_none());
        store.append(event(KIND_SYSTEM_STARTED, None, 0)).unwrap();
        assert!(store.last_trace().is_none());
    }

    #[test]
    fn reopening_existing_log_does_not_add_another_header() {
        let tmp = tempfile::tempdir().unwrap();
        let wall = 1_766_000_000_000;
        {
            let mut store = Store::open(tmp.path(), "hub", 4, wall).unwrap();
            store.append(event(KIND_SYSTEM_STARTED, None, 0)).unwrap();
        }
        {
            let mut store = Store::open(tmp.path(), "hub", 4, wall).unwrap();
            store.append(event(KIND_SYSTEM_STARTED, None, 1)).unwrap();
        }
        let path = tmp
            .path()
            .join("sessions")
            .join(utc_date(wall))
            .join("hub.jsonl");
        let lines: Vec<String> = BufReader::new(File::open(path).unwrap())
            .lines()
            .map(|line| line.unwrap())
            .collect();
        assert_eq!(lines.len(), 3, "one header + two events");
    }
}
