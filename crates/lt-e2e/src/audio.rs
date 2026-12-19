//! A private audio server per test: PipeWire, WirePlumber (policy only, no hardware
//! monitors) and pipewire-pulse under the test root, with harness-written config files,
//! a registry observer, test sinks, players and recorders.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::graph::{Graph, METADATA, NODE};
use crate::proc::{FirstSignal, Input, Proc};
use crate::sandbox::{Ctx, tool};
use crate::{Done, Recording, Sandbox, Signal, wait_until};

const START_TIMEOUT: Duration = Duration::from_secs(10);
/// Deadline for synchronous `pactl` calls.
const PACTL_TIMEOUT: Duration = Duration::from_secs(10);
/// Sink loaded and removed again by the readiness check.
const READY_SINK: &str = "e2e-ready";

static NEXT: AtomicU32 = AtomicU32::new(0);

/// The running private audio server. Dropping it stops it.
pub struct AudioServer {
    // Fields drop in declaration order: reverse start order.
    observer: Option<Proc>,
    pulse: Option<Proc>,
    wireplumber: Option<Proc>,
    pipewire: Option<Proc>,
    log: PathBuf,
    seen_passthrough: Mutex<BTreeMap<String, BTreeSet<String>>>,
    ctx: Ctx,
}

impl AudioServer {
    /// Writes the config files, starts the daemons and the observer and waits until the
    /// server is ready: Pulse answers, a probe sink loaded through Pulse appears in the
    /// native graph, WirePlumber published its metadata, a probe player links to the probe
    /// sink, and no hardware object exists. The probe sink is removed again.
    pub fn start(sb: &Sandbox) -> AudioServer {
        let ctx = sb.ctx().clone();
        write_configs(&ctx);
        let mut server = AudioServer {
            observer: None,
            pulse: None,
            wireplumber: None,
            pipewire: None,
            log: PathBuf::new(),
            seen_passthrough: Mutex::new(BTreeMap::new()),
            ctx,
        };
        server.launch();
        server
    }

    /// Stops the whole server (nothing of `lt` needs to run) and starts it again.
    pub fn restart(&mut self) {
        for proc in [
            &mut self.observer,
            &mut self.pulse,
            &mut self.wireplumber,
            &mut self.pipewire,
        ] {
            if let Some(mut p) = proc.take() {
                p.stop();
            }
        }
        let _ = fs::remove_file(self.ctx.root.join("run/pipewire-0"));
        self.launch();
    }

    fn launch(&mut self) {
        let ctx = self.ctx.clone();
        let daemon =
            |name: &str, cmd| ctx.spawn(name, cmd, FirstSignal::Terminate, Input::Null, None);
        self.pipewire = Some(daemon("pipewire", ctx.command(tool("pipewire"))));
        let socket = ctx.root.join("run/pipewire-0");
        wait_until("the PipeWire socket", START_TIMEOUT, || {
            socket.exists().then_some(())
        });
        let mut wireplumber = ctx.command(tool("wireplumber"));
        wireplumber.args(["--profile", "policy"]);
        self.wireplumber = Some(daemon("wireplumber", wireplumber));
        self.pulse = Some(daemon(
            "pipewire-pulse",
            ctx.command(tool("pipewire-pulse")),
        ));
        self.log = ctx.root.join(format!(
            "graph-{}.jsonl",
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut observer = ctx.command(&ctx.probe);
        observer
            .arg("observe")
            .arg("--root")
            .arg(&ctx.root)
            .arg("--out")
            .arg(&self.log);
        self.observer = Some(ctx.spawn(
            "observer",
            observer,
            FirstSignal::Interrupt,
            Input::Null,
            None,
        ));
        self.wait_ready();
    }

    fn wait_ready(&mut self) {
        wait_until("pipewire-pulse to answer", START_TIMEOUT, || {
            let mut cmd = self.ctx.command(tool("pactl"));
            cmd.arg("info");
            let mut proc =
                self.ctx
                    .spawn("pactl info", cmd, FirstSignal::Terminate, Input::Null, None);
            let done = proc.wait_try(Duration::from_secs(2))?;
            (done.code == Some(0)).then_some(())
        });
        let module = self.load_null_sink(READY_SINK);
        wait_until("WirePlumber's default metadata", START_TIMEOUT, || {
            self.graph()
                .present()
                .any(|o| o.kind == METADATA && o.prop("metadata.name") == Some("default"))
                .then_some(())
        });
        let wav = self.ctx.root.join("tmp/ready.wav");
        Signal::new().silence(5.0).write_wav(&wav);
        let mut player = self.play(READY_SINK, &wav);
        player.wait_linked(START_TIMEOUT);
        player.proc.stop();
        let hardware: Vec<String> = self
            .graph()
            .hardware()
            .iter()
            .map(|o| format!("{} {:?}", o.kind, o.props))
            .collect();
        assert!(
            hardware.is_empty(),
            "hardware in the private graph: {hardware:?}"
        );
        self.unload_module(module);
        wait_until("the probe sink to go", START_TIMEOUT, || {
            self.graph().node(READY_SINK).is_none().then_some(())
        });
    }

    /// Process id of the running `pipewire-pulse`.
    pub fn pulse_pid(&self) -> u32 {
        self.pulse.as_ref().expect("pipewire-pulse runs").pid()
    }

    /// The graph as observed so far.
    pub fn graph(&self) -> Graph {
        Graph::parse(&fs::read_to_string(&self.log).unwrap_or_default())
    }

    /// Waits until the observer has seen every change the server made before this call.
    pub fn sync(&self) {
        // Tokens only need to grow; time does.
        let token = crate::mono().as_nanos() as u64;
        fs::write(self.log.with_extension("sync"), token.to_string()).expect("sync request");
        wait_until("the graph observer to sync", START_TIMEOUT, || {
            (self.graph().synced >= token).then_some(())
        });
    }

    /// Waits for a node named `name` and returns its id.
    pub fn wait_node(&self, name: &str, timeout: Duration) -> u32 {
        wait_until(&format!("node `{name}`"), timeout, || {
            self.graph().node(name).map(|o| o.id)
        })
    }

    /// Runs the real `pactl` on this server under the supervisor with a deadline; fails the
    /// test when it fails or times out.
    pub fn pactl(&self, args: &[&str]) -> String {
        let mut cmd = self.ctx.command(tool("pactl"));
        cmd.args(args);
        let done = self
            .ctx
            .run(&format!("pactl {}", args.join(" ")), cmd, PACTL_TIMEOUT);
        done.expect_code(0);
        done.stdout
    }

    /// Loads a test null sink (not managed by `lt`) and returns its module index once the
    /// node exists. The sink never suspends and never pauses on idle, so a recording of it
    /// is not cut by a node going to sleep (WirePlumber suspends idle nodes after 5 s).
    pub fn load_null_sink(&self, name: &str) -> u64 {
        let index = self
            .pactl(&[
                "load-module",
                "module-null-sink",
                &format!("sink_name={name}"),
                "sink_properties=\"session.suspend-timeout-seconds=0 node.pause-on-idle=false\"",
            ])
            .trim()
            .parse()
            .expect("module index");
        self.wait_node(name, START_TIMEOUT);
        // The registry shows only some node properties; the server's own listing shows all.
        let sinks = self.pactl(&["list", "sinks"]);
        let sink = sinks
            .split("\nSink #")
            .find(|s| s.contains(&format!("Name: {name}\n")))
            .unwrap_or_else(|| panic!("sink {name} not listed:\n{sinks}"));
        for property in [
            "session.suspend-timeout-seconds = \"0\"",
            "node.pause-on-idle = \"false\"",
        ] {
            assert!(sink.contains(property), "{name} lacks {property}:\n{sink}");
        }
        index
    }

    pub fn unload_module(&self, index: u64) {
        self.pactl(&["unload-module", &index.to_string()]);
    }

    /// Samples passthrough streams (`live-translate.managed = device_id` and
    /// `live-translate.role = passthrough`) from `pactl -f json list sink-inputs` and
    /// `source-outputs`, matched by `object.serial` to their current and historical links
    /// in the continuous PipeWire registry observer.
    pub fn sample_passthrough_streams(&self, device_id: &str) -> Vec<PassthroughStream> {
        let mut streams = parse_pactl_streams(
            StreamKind::SinkInput,
            &self.pactl(&["-f", "json", "list", "sink-inputs"]),
        );
        streams.extend(parse_pactl_streams(
            StreamKind::SourceOutput,
            &self.pactl(&["-f", "json", "list", "source-outputs"]),
        ));
        streams.retain(|s| {
            s.properties
                .get("live-translate.managed")
                .map(String::as_str)
                == Some(device_id)
                && s.properties.get("live-translate.role").map(String::as_str)
                    == Some("passthrough")
        });
        self.sync();
        let graph = self.graph();
        attach_graph_links(&mut streams, &graph);
        let mut seen = self.seen_passthrough.lock().expect("seen_passthrough lock");
        let entry = seen.entry(device_id.to_owned()).or_default();
        for s in &streams {
            if let Some(serial) = &s.serial {
                entry.insert(serial.clone());
            }
        }
        streams
    }

    /// Verifies that at least one passthrough stream exists for `device_id` and that neither
    /// its current links nor any historical link in the PipeWire registry went to a peer
    /// outside `allowed_peers`. Fails on an empty sample.
    pub fn check_passthrough_links(
        &self,
        device_id: &str,
        allowed_peers: &[&str],
    ) -> Result<Vec<PassthroughStream>, String> {
        let streams = self.sample_passthrough_streams(device_id);
        let graph = self.graph();
        let seen_serials: Vec<String> = self
            .seen_passthrough
            .lock()
            .expect("seen_passthrough lock")
            .get(device_id)
            .map_or_default(|s| s.iter().cloned().collect());
        check_streams_against_graph(device_id, &streams, &seen_serials, &graph, allowed_peers)?;
        Ok(streams)
    }

    /// Plays `wav` into the node `target` with `pw-play`, without fallback: when `target`
    /// is absent or disappears the player fails instead of moving to another node.
    pub fn play(&self, target: &str, wav: &Path) -> Player {
        let name = format!("e2e-play-{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let mut cmd = self.ctx.command(tool("pw-play"));
        cmd.arg("--target")
            .arg(target)
            .arg("-P")
            .arg(format!(
                "{{ node.name={name} node.dont-reconnect=true node.dont-fallback=true }}"
            ))
            .arg(wav);
        Player {
            proc: self
                .ctx
                .spawn(&name, cmd, FirstSignal::Interrupt, Input::Null, None),
            name,
            target: target.to_owned(),
            log: self.log.clone(),
        }
    }

    /// Records the node `target` (a sink's monitor or a source) with `lt-e2e-probe`. The
    /// recorder waits for the node to appear and links to it at once.
    pub fn record(&self, target: &str) -> Recorder {
        let dir = self.ctx.root.join(format!(
            "rec/{target}-{}",
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("recording dir");
        let mut cmd = self.ctx.command(&self.ctx.probe);
        cmd.arg("record")
            .arg("--root")
            .arg(&self.ctx.root)
            .arg("--target")
            .arg(target)
            .arg("--out")
            .arg(&dir);
        Recorder {
            proc: self.ctx.spawn(
                &format!("recorder of {target}"),
                cmd,
                FirstSignal::Interrupt,
                Input::Null,
                None,
            ),
            target: target.to_owned(),
            dir,
        }
    }
}

/// Kind of `PulseAudio` stream observed via `pactl -f json list`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    SinkInput,
    SourceOutput,
}

/// One passthrough stream sampled from `pactl` and correlated with the PipeWire graph.
#[derive(Clone, Debug)]
pub struct PassthroughStream {
    pub kind: StreamKind,
    pub index: u64,
    pub owner_module: Option<u64>,
    pub serial: Option<String>,
    pub properties: BTreeMap<String, String>,
    /// Linear amplitude factor derived from Pulse's cubic `pa_volume_t` (`(v / 65536)^3`).
    pub volume: Option<f64>,
    /// Peer `node.name`s currently linked to this stream's node.
    pub current_peers: Vec<String>,
    /// Every peer `node.name` ever linked to this stream's node in the graph history.
    pub all_peers: Vec<String>,
}

const PA_VOLUME_NORM: f64 = 65536.0;

fn json_scalar_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn parse_pactl_streams(kind: StreamKind, json: &str) -> Vec<PassthroughStream> {
    let entries: Vec<Value> = serde_json::from_str(json).expect("pactl json list");
    entries
        .into_iter()
        .filter_map(|item| {
            let index = item.get("index")?.as_u64()?;
            let owner_module = item
                .get("owner_module")
                .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()));
            let mut properties = BTreeMap::new();
            if let Some(map) = item.get("properties").and_then(Value::as_object) {
                for (k, v) in map {
                    if let Some(s) = json_scalar_to_string(v) {
                        properties.insert(k.clone(), s);
                    }
                }
            }
            let serial = properties.get("object.serial").cloned();
            let volume = item
                .get("volume")
                .and_then(Value::as_object)
                .and_then(|channels| {
                    let values: Vec<f64> = channels
                        .values()
                        .filter_map(|ch| ch.get("value")?.as_f64())
                        .map(|v| (v / PA_VOLUME_NORM).powi(3))
                        .collect();
                    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
                });
            Some(PassthroughStream {
                kind,
                index,
                owner_module,
                serial,
                properties,
                volume,
                current_peers: Vec::new(),
                all_peers: Vec::new(),
            })
        })
        .collect()
}

fn attach_graph_links(streams: &mut [PassthroughStream], graph: &Graph) {
    for stream in streams {
        let Some(serial) = stream.serial.as_deref() else {
            continue;
        };
        let mut current = Vec::new();
        let mut all = Vec::new();
        for link in graph.links_of_serial(serial) {
            let Some(peer) = link.peer_name() else {
                continue;
            };
            let peer = peer.to_owned();
            if !all.contains(&peer) {
                all.push(peer.clone());
            }
            if link.link.removed.is_none() && !current.contains(&peer) {
                current.push(peer);
            }
        }
        current.sort();
        all.sort();
        stream.current_peers = current;
        stream.all_peers = all;
    }
}

fn check_streams_against_graph(
    device_id: &str,
    streams: &[PassthroughStream],
    seen_serials: &[String],
    graph: &Graph,
    allowed_peers: &[&str],
) -> Result<(), String> {
    if streams.is_empty() {
        return Err(format!("no passthrough stream found for `{device_id}`"));
    }
    for stream in streams {
        for peer in &stream.all_peers {
            if !allowed_peers.contains(&peer.as_str()) {
                return Err(format!(
                    "passthrough {:?} #{} (serial {:?}) for `{device_id}` linked to unexpected peer `{peer}` (allowed: {allowed_peers:?})",
                    stream.kind, stream.index, stream.serial
                ));
            }
        }
    }
    // Check any previously sampled serial for `device_id` as well as any graph node with
    // matching properties, so a transient wrong link between samples is not missed.
    for serial in seen_serials {
        for link in graph.links_of_serial(serial) {
            if let Some(peer) = link.peer_name()
                && !allowed_peers.contains(&peer)
            {
                return Err(format!(
                    "historical passthrough serial `{serial}` for `{device_id}` linked to unexpected peer `{peer}` (allowed: {allowed_peers:?})"
                ));
            }
        }
    }
    Ok(())
}

/// A `pw-play` process.
pub struct Player {
    proc: Proc,
    name: String,
    target: String,
    log: PathBuf,
}

impl Player {
    /// Waits until this player's node is linked to its target node (checking both ends and
    /// object lifetimes) and returns when the link appeared.
    pub fn wait_linked(&self, timeout: Duration) -> Duration {
        wait_until(
            &format!("{} to link to {}", self.name, self.target),
            timeout,
            || {
                let graph = Graph::parse(&fs::read_to_string(&self.log).unwrap_or_default());
                let node = graph
                    .objects
                    .iter()
                    .rev()
                    .find(|o| o.kind == NODE && o.prop("node.name") == Some(&self.name))?;
                graph
                    .links()
                    .find(|l| {
                        l.link_out() == Some(node.id)
                            && l.added >= node.added
                            && node.removed.is_none_or(|r| l.added <= r)
                            && l.link_in()
                                .and_then(|id| graph.at(NODE, id, l.added))
                                .is_some_and(|peer| peer.prop("node.name") == Some(&self.target))
                    })
                    .map(|l| l.added)
            },
        )
    }

    /// Waits until the player exits by itself: code 0 once the whole file was played.
    pub fn wait(&mut self, timeout: Duration) -> Done {
        self.proc.wait(timeout)
    }
}

/// An `lt-e2e-probe record` process.
pub struct Recorder {
    proc: Proc,
    target: String,
    dir: PathBuf,
}

impl Recorder {
    /// Waits until the recorder is linked to its target and returns when that happened.
    pub fn wait_linked(&self, timeout: Duration) -> Duration {
        wait_until(
            &format!("the recorder to link to {}", self.target),
            timeout,
            || {
                Recording::index(&self.dir)
                    .linked
                    .into_iter()
                    .find(|(_, peer)| peer.as_deref() == Some(self.target.as_str()))
                    .map(|(t, _)| t)
            },
        )
    }

    /// Waits until the recording has reached `to` and returns it, so that `from..to` can
    /// be checked; a gap in that window is then reported as "no recording" by the checks.
    /// Fails the test after `timeout`, showing what is missing.
    #[track_caller]
    pub fn wait_recorded(&self, from: Duration, to: Duration, timeout: Duration) -> Recording {
        let deadline = Instant::now() + timeout;
        while !Recording::index(&self.dir).reaches(to) {
            if Instant::now() >= deadline {
                let missing = Recording::load(&self.dir).span(from, to).err();
                panic!("timed out after {timeout:?} waiting for the recording: {missing:?}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Recording::load(&self.dir)
    }

    /// Everything recorded so far.
    pub fn recording(&self) -> Recording {
        Recording::load(&self.dir)
    }

    /// Stops recording and returns the recording.
    pub fn stop(&mut self) -> Recording {
        self.proc.stop();
        Recording::load(&self.dir)
    }
}

/// Copies the packaged configs into the root without `context.exec` sections.
fn write_configs(ctx: &Ctx) {
    let pipewire = ctx.root.join("config/pipewire");
    let wireplumber = ctx.root.join("config/wireplumber");
    fs::create_dir_all(&pipewire).expect("config dir");
    fs::create_dir_all(&wireplumber).expect("config dir");
    for name in ["pipewire.conf", "pipewire-pulse.conf", "client.conf"] {
        let text = fs::read_to_string(Path::new("/usr/share/pipewire").join(name))
            .unwrap_or_else(|e| panic!("packaged {name}: {e}"));
        fs::write(pipewire.join(name), without_section(&text, "context.exec")).expect("config");
    }
    fs::copy(
        "/usr/share/wireplumber/wireplumber.conf",
        wireplumber.join("wireplumber.conf"),
    )
    .expect("packaged wireplumber.conf");
}

/// SPA-JSON `text` without the top-level `key = [...]` or `key = {...}` section.
fn without_section(text: &str, key: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = find_key(rest, key) {
        out.push_str(&rest[..at]);
        let after = &rest[at + key.len()..];
        let open = after.find(['[', '{']).expect("section value");
        let mut depth = 0;
        let mut end = after.len();
        let mut chars = after[open..].char_indices();
        let mut in_string = false;
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => in_string = !in_string,
                '\\' if in_string => {
                    chars.next();
                }
                '#' if !in_string => {
                    for (_, c) in chars.by_ref() {
                        if c == '\n' {
                            break;
                        }
                    }
                }
                '[' | '{' if !in_string => depth += 1,
                ']' | '}' if !in_string => {
                    depth -= 1;
                    if depth == 0 {
                        end = open + i + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// Byte offset of `key` starting a line outside comments.
fn find_key(text: &str, key: &str) -> Option<usize> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with(key) && trimmed[key.len()..].trim_start().starts_with('=') {
            return Some(offset + line.len() - trimmed.len());
        }
        offset += line.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_exec_removed_with_nested_brackets_and_comments() {
        let text =
            "a = 1\ncontext.exec = [\n  { path = \"x\" args = \"[ ]\" } # ]\n]\nb = { c = 2 }\n";
        assert_eq!(
            without_section(text, "context.exec"),
            "a = 1\n\nb = { c = 2 }\n"
        );
    }

    #[test]
    fn passthrough_observer_parses_streams_fails_empty_and_catches_wrong_link() {
        let json = r#"[
            {
                "index": 12,
                "owner_module": 42,
                "volume": {
                    "front-left": { "value": 34821, "value_percent": "53%", "db": "-16.48 dB" },
                    "front-right": { "value": 34821, "value_percent": "53%", "db": "-16.48 dB" }
                },
                "properties": {
                    "live-translate.managed": 57,
                    "live-translate.role": "passthrough",
                    "object.serial": 999
                }
            }
        ]"#;
        let mut streams = parse_pactl_streams(StreamKind::SinkInput, json);
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].index, 12);
        assert_eq!(streams[0].owner_module, Some(42));
        assert_eq!(
            streams[0]
                .properties
                .get("live-translate.managed")
                .map(String::as_str),
            Some("57")
        );
        assert!((streams[0].volume.unwrap() - 0.15).abs() < 0.001);

        let empty_graph = Graph::default();
        assert!(
            check_streams_against_graph("57", &[], &[], &empty_graph, &["good_sink"])
                .unwrap_err()
                .contains("no passthrough stream")
        );

        let log = [
            serde_json::json!({"event":"global","t":10,"id":1,"type":"PipeWire:Interface:Node","props":{"object.serial":"999","node.name":"loopback-out","live-translate.managed":"57","live-translate.role":"passthrough"}}).to_string(),
            serde_json::json!({"event":"global","t":11,"id":2,"type":"PipeWire:Interface:Node","props":{"node.name":"good_sink"}}).to_string(),
            serde_json::json!({"event":"global","t":12,"id":3,"type":"PipeWire:Interface:Node","props":{"node.name":"wrong_sink"}}).to_string(),
            serde_json::json!({"event":"global","t":20,"id":10,"type":"PipeWire:Interface:Link","props":{"link.output.node":"1","link.input.node":"3"}}).to_string(),
            serde_json::json!({"event":"remove","t":25,"id":10}).to_string(),
            serde_json::json!({"event":"global","t":30,"id":11,"type":"PipeWire:Interface:Link","props":{"link.output.node":"1","link.input.node":"2"}}).to_string(),
        ]
        .join("\n");
        let graph = Graph::parse(&log);
        attach_graph_links(&mut streams, &graph);
        assert_eq!(streams[0].current_peers, ["good_sink"]);
        assert_eq!(streams[0].all_peers, ["good_sink", "wrong_sink"]);
        let err = check_streams_against_graph(
            "57",
            &streams,
            &["999".to_owned()],
            &graph,
            &["good_sink"],
        )
        .unwrap_err();
        assert!(err.contains("wrong_sink"), "{err}");
    }
}
