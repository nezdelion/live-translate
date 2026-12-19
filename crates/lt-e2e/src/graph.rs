//! The private graph as seen by the registry observer (`lt-e2e-probe observe`): every
//! `global` and `global_remove` event with its time, so even a link that existed for a
//! millisecond is in the history.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;

/// Object types of the registry.
pub const NODE: &str = "PipeWire:Interface:Node";
pub const LINK: &str = "PipeWire:Interface:Link";
pub const CLIENT: &str = "PipeWire:Interface:Client";
pub const DEVICE: &str = "PipeWire:Interface:Device";
pub const METADATA: &str = "PipeWire:Interface:Metadata";

/// One line of the observer log.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
pub enum Event {
    Global {
        t: u64,
        id: u32,
        #[serde(rename = "type")]
        kind: String,
        #[serde(default)]
        props: BTreeMap<String, String>,
    },
    Remove {
        t: u64,
        id: u32,
    },
    Synced {
        t: u64,
        token: u64,
    },
}

/// A registry object and its lifetime.
#[derive(Clone, Debug)]
pub struct Object {
    pub id: u32,
    pub kind: String,
    pub props: BTreeMap<String, String>,
    pub added: Duration,
    pub removed: Option<Duration>,
}

impl Object {
    pub fn prop(&self, key: &str) -> Option<&str> {
        self.props.get(key).map(String::as_str)
    }

    fn num(&self, key: &str) -> Option<u32> {
        self.prop(key)?.parse().ok()
    }

    /// Output node of a link.
    pub fn link_out(&self) -> Option<u32> {
        self.num("link.output.node")
    }

    /// Input node of a link.
    pub fn link_in(&self) -> Option<u32> {
        self.num("link.input.node")
    }
}

/// A link of a process's stream (see [`Graph::links_of_pid`]).
#[derive(Clone, Copy, Debug)]
pub struct StreamLink<'a> {
    /// The link, with its lifetime.
    pub link: &'a Object,
    /// The process's node.
    pub node: &'a Object,
    /// The node at the other end; `None` when the observer never saw it.
    pub peer: Option<&'a Object>,
    /// The process's node is the link's output (it plays into `peer`).
    pub outgoing: bool,
}

impl StreamLink<'_> {
    /// `node.name` of the other end.
    pub fn peer_name(&self) -> Option<&str> {
        self.peer?.prop("node.name")
    }
}

/// The observer log parsed into objects (ids are reused by PipeWire, so objects are kept
/// in creation order with their lifetimes).
#[derive(Clone, Debug, Default)]
pub struct Graph {
    pub objects: Vec<Object>,
    /// Highest sync token answered so far.
    pub synced: u64,
}

impl Graph {
    pub fn parse(log: &str) -> Graph {
        let mut graph = Graph::default();
        // A line being written may be incomplete; it is read next time.
        for event in log
            .lines()
            .filter_map(|l| serde_json::from_str::<Event>(l).ok())
        {
            match event {
                Event::Global { t, id, kind, props } => graph.objects.push(Object {
                    id,
                    kind,
                    props,
                    added: Duration::from_nanos(t),
                    removed: None,
                }),
                Event::Remove { t, id } => {
                    if let Some(o) = graph
                        .objects
                        .iter_mut()
                        .rev()
                        .find(|o| o.id == id && o.removed.is_none())
                    {
                        o.removed = Some(Duration::from_nanos(t));
                    }
                }
                Event::Synced { token, .. } => graph.synced = graph.synced.max(token),
            }
        }
        graph
    }

    /// Objects present now.
    pub fn present(&self) -> impl Iterator<Item = &Object> {
        self.objects.iter().filter(|o| o.removed.is_none())
    }

    /// The present node named `name`.
    pub fn node(&self, name: &str) -> Option<&Object> {
        self.present()
            .find(|o| o.kind == NODE && o.prop("node.name") == Some(name))
    }

    /// Names of present audio sinks and sources, sorted; a name twice in the graph is
    /// listed twice.
    pub fn endpoints(&self) -> Vec<String> {
        self.endpoint_identities()
            .into_iter()
            .map(|(name, _, _, _)| name)
            .collect()
    }

    /// Identity of every present audio sink and source: `(node.name, id, object.serial,
    /// added)`, sorted, so a replaced node with the same name is distinguished from the
    /// original even when PipeWire reuses its numeric id.
    pub fn endpoint_identities(&self) -> Vec<(String, u32, Option<String>, Duration)> {
        let mut items: Vec<(String, u32, Option<String>, Duration)> = self
            .present()
            .filter(|o| {
                o.kind == NODE
                    && o.prop("media.class").is_some_and(|c| {
                        c.starts_with("Audio/Sink") || c.starts_with("Audio/Source")
                    })
            })
            .filter_map(|o| {
                Some((
                    o.prop("node.name")?.to_owned(),
                    o.id,
                    o.prop("object.serial").map(str::to_owned),
                    o.added,
                ))
            })
            .collect();
        items.sort();
        items
    }

    /// Every link ever seen, present or removed.
    pub fn links(&self) -> impl Iterator<Item = &Object> {
        self.objects.iter().filter(|o| o.kind == LINK)
    }

    /// The object of `kind` that had `id` at time `t` (ids are reused).
    pub fn at(&self, kind: &str, id: u32, t: Duration) -> Option<&Object> {
        self.objects.iter().rev().find(|o| {
            o.kind == kind && o.id == id && o.added <= t && o.removed.is_none_or(|r| r >= t)
        })
    }

    /// Every link ever made to or from a node of process `pid` (a node whose `client.id`
    /// is a `Client` with `pipewire.sec.pid` = `pid`), present or removed, with both ends
    /// resolved as they were when the link appeared.
    pub fn links_of_pid(&self, pid: u32) -> Vec<StreamLink<'_>> {
        let pid = pid.to_string();
        let ours = |id: u32, t: Duration| {
            self.at(NODE, id, t).filter(|node| {
                let client = node.prop("client.id").and_then(|c| c.parse().ok());
                client
                    .and_then(|c| self.at(CLIENT, c, node.added))
                    .is_some_and(|c| c.prop("pipewire.sec.pid") == Some(&pid))
            })
        };
        self.links()
            .filter_map(|link| {
                let (out, input, t) = (link.link_out()?, link.link_in()?, link.added);
                let (node, outgoing) = match ours(out, t) {
                    Some(node) => (node, true),
                    None => (ours(input, t)?, false),
                };
                let peer = self.at(NODE, if outgoing { input } else { out }, t);
                Some(StreamLink {
                    link,
                    node,
                    peer,
                    outgoing,
                })
            })
            .collect()
    }

    /// Every link ever made to or from a node with `object.serial == serial`, present or
    /// removed, with both ends resolved as they were when the link appeared.
    pub fn links_of_serial(&self, serial: &str) -> Vec<StreamLink<'_>> {
        let matching = |id: u32, t: Duration| {
            self.at(NODE, id, t)
                .filter(|node| node.prop("object.serial") == Some(serial))
        };
        self.links()
            .filter_map(|link| {
                let (out, input, t) = (link.link_out()?, link.link_in()?, link.added);
                let (node, outgoing) = match matching(out, t) {
                    Some(node) => (node, true),
                    None => (matching(input, t)?, false),
                };
                let peer = self.at(NODE, if outgoing { input } else { out }, t);
                Some(StreamLink {
                    link,
                    node,
                    peer,
                    outgoing,
                })
            })
            .collect()
    }

    /// Every link ever made to or from any node matching `predicate`, present or removed.
    pub fn links_matching(&self, predicate: impl Fn(&Object) -> bool) -> Vec<StreamLink<'_>> {
        let matching = |id: u32, t: Duration| self.at(NODE, id, t).filter(|node| predicate(node));
        self.links()
            .filter_map(|link| {
                let (out, input, t) = (link.link_out()?, link.link_in()?, link.added);
                let (node, outgoing) = match matching(out, t) {
                    Some(node) => (node, true),
                    None => (matching(input, t)?, false),
                };
                let peer = self.at(NODE, if outgoing { input } else { out }, t);
                Some(StreamLink {
                    link,
                    node,
                    peer,
                    outgoing,
                })
            })
            .collect()
    }

    /// Present objects that come from hardware: devices, or nodes with a `device.api`.
    pub fn hardware(&self) -> Vec<&Object> {
        self.present()
            .filter(|o| o.kind == DEVICE || (o.kind == NODE && o.prop("device.api").is_some()))
            .collect()
    }
}
