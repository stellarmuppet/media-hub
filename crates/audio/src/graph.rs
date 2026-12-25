//! Logical audio graph: buses, streams, links, taps, duck rules (design §2.3).
//!
//! The agent-facing model is a simple patchbay, not the raw PipeWire graph.
//! References are canonical strings (`bus:interaction`, `stream:sfx.chime`,
//! `source:local.default`, `sink:local.default`, `tap:name`).

use std::collections::{BTreeMap, BTreeSet};

use media_hub_protocol::audio::{
    BusInfo, DuckRuleInfo, LinkInfo, StreamClass, StreamInfo, TapInfo,
};

/// Default buses every hub graph starts with.
pub const DEFAULT_BUSES: [&str; 3] = ["bus:interaction", "bus:content", "bus:master"];
/// Reserved stream fed by the virtual content sink.
pub const CONTENT_SINK_STREAM: &str = "stream:content.sink";

#[derive(Debug, Clone, PartialEq)]
pub struct NodeState {
    pub gain_db: f32,
    pub muted: bool,
}

impl Default for NodeState {
    fn default() -> Self {
        Self {
            gain_db: 0.0,
            muted: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StreamNode {
    pub class: StreamClass,
    pub channels: u16,
    pub tags: Vec<String>,
    pub gain: NodeState,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DuckRule {
    pub id: String,
    pub when: StreamClass,
    /// Canonical `bus:...` or `stream:...` reference.
    pub target: String,
    pub db: f32,
    pub attack_ms: u32,
    pub release_ms: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TapSpec {
    pub name: String,
    /// Canonical source/bus/stream reference.
    pub target: String,
    pub ring_ms: u32,
}

#[derive(Debug, Clone)]
pub struct Graph {
    pub buses: BTreeMap<String, NodeState>,
    pub streams: BTreeMap<String, StreamNode>,
    pub links: BTreeSet<(String, String)>,
    pub taps: BTreeMap<String, TapSpec>,
    pub duck_rules: Vec<DuckRule>,
    pub next_duck_seq: u32,
}

impl Graph {
    /// Fresh graph with the three default buses, default links
    /// (`interaction -> master`, `content -> master`, `master -> sink:local.default`)
    /// and the reserved content sink stream linked to `bus:content`.
    pub fn with_defaults() -> Self {
        let mut buses = BTreeMap::new();
        for name in DEFAULT_BUSES {
            buses.insert(name.to_owned(), NodeState::default());
        }
        let mut streams = BTreeMap::new();
        streams.insert(
            CONTENT_SINK_STREAM.to_owned(),
            StreamNode {
                class: StreamClass::Content,
                channels: 2,
                tags: vec!["hub".to_owned(), "content-sink".to_owned()],
                gain: NodeState::default(),
            },
        );
        let mut links = BTreeSet::new();
        for (from, to) in [
            ("bus:interaction", "bus:master"),
            ("bus:content", "bus:master"),
            ("bus:master", "sink:local.default"),
            (CONTENT_SINK_STREAM, "bus:content"),
        ] {
            links.insert((from.to_owned(), to.to_owned()));
        }
        Self {
            buses,
            streams,
            links,
            taps: BTreeMap::new(),
            duck_rules: Vec::new(),
            next_duck_seq: 1,
        }
    }

    pub fn ensure_stream(
        &mut self,
        stream_ref: &str,
        class: StreamClass,
        channels: u16,
        tags: Vec<String>,
    ) -> bool {
        if self.streams.contains_key(stream_ref) {
            return false;
        }
        self.streams.insert(
            stream_ref.to_owned(),
            StreamNode {
                class,
                channels,
                tags,
                gain: NodeState::default(),
            },
        );
        true
    }

    /// Add the default `stream -> class bus` link for a stream if it has no
    /// outgoing audio links yet.
    pub fn autolink_stream(&mut self, stream_ref: &str) {
        let Some(node) = self.streams.get(stream_ref) else {
            return;
        };
        let bus = node.class.default_bus();
        let has_bus_link = self
            .links
            .iter()
            .any(|(from, to)| from == stream_ref && to.starts_with("bus:"));
        if !has_bus_link && self.buses.contains_key(bus) {
            self.links.insert((stream_ref.to_owned(), bus.to_owned()));
        }
    }

    pub fn bus_info(&self) -> Vec<BusInfo> {
        self.buses
            .iter()
            .map(|(name, state)| BusInfo {
                name: name.clone(),
                gain_db: state.gain_db,
                muted: state.muted,
            })
            .collect()
    }

    pub fn link_info(&self) -> Vec<LinkInfo> {
        self.links
            .iter()
            .map(|(from, to)| LinkInfo {
                from: from.clone(),
                to: to.clone(),
            })
            .collect()
    }

    pub fn next_duck_id(&mut self) -> String {
        loop {
            let id = format!("duck-{}", self.next_duck_seq);
            self.next_duck_seq += 1;
            if !self.duck_rules.iter().any(|r| r.id == id) {
                return id;
            }
        }
    }

    pub fn stream_info(
        &self,
        active: &BTreeSet<String>,
        queued: &BTreeSet<String>,
    ) -> Vec<StreamInfo> {
        self.streams
            .iter()
            .map(|(name, node)| StreamInfo {
                name: name.clone(),
                class: node.class,
                channels: node.channels,
                gain_db: node.gain.gain_db,
                muted: node.gain.muted,
                state: if active.contains(name) {
                    "active".to_owned()
                } else if queued.contains(name) {
                    "queued".to_owned()
                } else {
                    "idle".to_owned()
                },
                tags: node.tags.clone(),
            })
            .collect()
    }

    pub fn duck_rule_info(&self) -> Vec<DuckRuleInfo> {
        self.duck_rules
            .iter()
            .map(|rule| DuckRuleInfo {
                id: rule.id.clone(),
                when: rule.when,
                target: rule.target.clone(),
                db: rule.db,
                attack_ms: rule.attack_ms,
                release_ms: rule.release_ms,
                active: false,
                current_db: 0.0,
            })
            .collect()
    }

    pub fn tap_info(
        &self,
        retained: &BTreeMap<String, u64>,
        channels: &BTreeMap<String, u16>,
    ) -> Vec<TapInfo> {
        self.taps
            .values()
            .map(|tap| TapInfo {
                name: tap.name.clone(),
                target: tap.target.clone(),
                ring_ms: tap.ring_ms,
                channels: channels.get(&tap.name).copied().unwrap_or(2),
                retained_frames: retained.get(&tap.name).copied().unwrap_or(0),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_graph_has_buses_links_and_content_stream() {
        let graph = Graph::with_defaults();
        assert_eq!(graph.buses.len(), 3);
        assert!(graph.buses.contains_key("bus:interaction"));
        assert!(graph.buses.contains_key("bus:content"));
        assert!(graph.buses.contains_key("bus:master"));
        assert!(graph
            .links
            .contains(&("bus:interaction".into(), "bus:master".into())));
        assert!(graph
            .links
            .contains(&("bus:content".into(), "bus:master".into())));
        assert!(graph
            .links
            .contains(&("bus:master".into(), "sink:local.default".into())));
        assert!(graph
            .links
            .contains(&(CONTENT_SINK_STREAM.into(), "bus:content".into())));
        assert_eq!(
            graph.streams[CONTENT_SINK_STREAM].class,
            StreamClass::Content
        );
        assert!(graph.duck_rules.is_empty());
    }

    #[test]
    fn ensure_stream_and_autolink() {
        let mut graph = Graph::with_defaults();
        assert!(graph.ensure_stream("stream:sfx.chime", StreamClass::Sfx, 1, vec![]));
        assert!(!graph.ensure_stream("stream:sfx.chime", StreamClass::Sfx, 1, vec![]));
        graph.autolink_stream("stream:sfx.chime");
        assert!(graph
            .links
            .contains(&("stream:sfx.chime".into(), "bus:interaction".into())));
        // Second call is a no-op (already linked).
        graph.autolink_stream("stream:sfx.chime");
        assert_eq!(
            graph
                .links
                .iter()
                .filter(|(f, _)| f == "stream:sfx.chime")
                .count(),
            1
        );
        // Content streams go to the content bus.
        graph.ensure_stream("stream:content.music", StreamClass::Content, 2, vec![]);
        graph.autolink_stream("stream:content.music");
        assert!(graph
            .links
            .contains(&("stream:content.music".into(), "bus:content".into())));
        // Explicit routing is preserved.
        graph.ensure_stream("stream:response.1", StreamClass::Response, 1, vec![]);
        graph
            .links
            .insert(("stream:response.1".into(), "bus:master".into()));
        graph.autolink_stream("stream:response.1");
        assert!(!graph
            .links
            .contains(&("stream:response.1".into(), "bus:interaction".into())));
    }

    #[test]
    fn duck_ids_are_unique() {
        let mut graph = Graph::with_defaults();
        assert_eq!(graph.next_duck_id(), "duck-1");
        assert_eq!(graph.next_duck_id(), "duck-2");
        graph.duck_rules.push(DuckRule {
            id: "duck-3".into(),
            when: StreamClass::Response,
            target: "bus:content".into(),
            db: -12.0,
            attack_ms: 150,
            release_ms: 400,
        });
        assert_eq!(graph.next_duck_id(), "duck-4");
    }
}
