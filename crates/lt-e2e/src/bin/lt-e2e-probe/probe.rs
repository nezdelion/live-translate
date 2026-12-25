//! Helper of the end-to-end harness, always started with the fixture's environment:
//!
//! - `record --root R --target NODE --out DIR`: waits for `NODE`, links a capture stream to
//!   it at once (its monitor for a sink), never to anything else, and writes `DIR/pcm`
//!   (s16le mono 48 kHz) and `DIR/index.jsonl` (`buffer` with frames, delivery time, graph
//!   time and graph position, `linked`, `state`);
//! - `observe --root R --out FILE`: writes every registry `global` (with all properties)
//!   and `global_remove` to `FILE`; answers sync requests written to `FILE.sync`;
//! - `shim DIR TOOL ARGS`: the `pactl`/`pw-dump` shim (see `lt_e2e::shim`).
//!
//! Times are `CLOCK_MONOTONIC` nanoseconds. PipeWire modes connect only to the socket in
//! `PIPEWIRE_REMOTE`, which the fixture sets to an absolute path; they refuse to start unless
//! it is one under the root `R`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;

use lt_e2e::RATE;
use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::spa::param::audio::{AudioFormat, AudioInfoRaw};
use pw::spa::pod::Pod;
use pw::stream::{StreamFlags, StreamRc, StreamState};
use pw::types::ObjectType;
use serde_json::json;

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("shim") && args.len() >= 3 {
        let code = lt_e2e::shim::main(Path::new(&args[1]), &args[2], &args[3..]);
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }
    let option = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let Some(root) = option("--root") else {
        eprintln!("usage: lt-e2e-probe record|observe --root ROOT ...");
        return ExitCode::from(2);
    };
    let socket = match socket_under(Path::new(&root)) {
        Ok(socket) => socket,
        Err(e) => {
            eprintln!("lt-e2e-probe: refusing to start: {e}");
            return ExitCode::from(3);
        }
    };
    let result = match (args[0].as_str(), option("--out"), option("--target")) {
        ("record", Some(out), Some(target)) => record(&socket, &target, Path::new(&out)),
        ("observe", Some(out), _) => observe(&socket, Path::new(&out)),
        _ => Err(format!("bad arguments: {args:?}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lt-e2e-probe: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The PipeWire socket of the environment: `PIPEWIRE_REMOTE`, an absolute path under `root`.
fn socket_under(root: &Path) -> Result<PathBuf, String> {
    let socket = PathBuf::from(std::env::var("PIPEWIRE_REMOTE").unwrap_or_default());
    if socket.is_absolute() && socket.starts_with(root) {
        Ok(socket)
    } else {
        Err(format!(
            "PIPEWIRE_REMOTE `{}` is not an absolute path under the test root {}",
            socket.display(),
            root.display()
        ))
    }
}

fn now() -> u64 {
    lt_e2e::mono().as_nanos() as u64
}

fn line(file: &mut File, value: &serde_json::Value) {
    let mut text = value.to_string();
    text.push('\n');
    file.write_all(text.as_bytes()).expect("write log");
}

/// Main loop, context and core connected to `socket` by absolute path.
struct Connection {
    main_loop: pw::main_loop::MainLoopRc,
    _context: pw::context::ContextRc,
    core: pw::core::CoreRc,
    _listener: pw::core::Listener,
}

fn connect(socket: &Path) -> Result<Connection, String> {
    pw::init();
    let main_loop = pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
    let context = pw::context::ContextRc::new(&main_loop, None).map_err(|e| e.to_string())?;
    let core = context
        .connect_rc(Some(properties! {
            *pw::keys::REMOTE_NAME => socket.display().to_string(),
        }))
        .map_err(|e| format!("connect to {}: {e}", socket.display()))?;
    let quit = main_loop.downgrade();
    let listener = core
        .add_listener_local()
        .error(move |id, _, res, message| {
            if id == pw::core::PW_ID_CORE {
                eprintln!("lt-e2e-probe: core error {res}: {message}");
                if let Some(main_loop) = quit.upgrade() {
                    main_loop.quit();
                }
            }
        })
        .register();
    Ok(Connection {
        main_loop,
        _context: context,
        core,
        _listener: listener,
    })
}

fn observe(socket: &Path, out: &Path) -> Result<(), String> {
    let conn = connect(socket)?;
    let registry = conn.core.get_registry_rc().map_err(|e| e.to_string())?;
    let log = Rc::new(RefCell::new(
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(out)
            .map_err(|e| e.to_string())?,
    ));
    let _registry = registry
        .add_listener_local()
        .global({
            let log = log.clone();
            move |global| {
                let props: serde_json::Map<String, serde_json::Value> = global
                    .props
                    .map_or_default(|p| p.iter().map(|(k, v)| (k.to_owned(), v.into())).collect());
                line(
                    &mut log.borrow_mut(),
                    &json!({"event": "global", "t": now(), "id": global.id,
                            "type": global.type_.to_str(), "props": props}),
                );
            }
        })
        .global_remove({
            let log = log.clone();
            move |id| {
                line(
                    &mut log.borrow_mut(),
                    &json!({"event": "remove", "t": now(), "id": id}),
                );
            }
        })
        .register();
    // Sync requests: a token in `<out>.sync`, answered after a core round trip.
    let request = out.with_extension("sync");
    let pending: Rc<RefCell<HashMap<i32, u64>>> = Rc::default();
    let answered = Rc::new(Cell::new(0u64));
    let _done = conn
        .core
        .add_listener_local()
        .done({
            let (pending, log) = (pending.clone(), log.clone());
            move |id, seq| {
                if id != pw::core::PW_ID_CORE {
                    return;
                }
                if let Some(token) = pending.borrow_mut().remove(&seq.seq()) {
                    line(
                        &mut log.borrow_mut(),
                        &json!({"event": "synced", "t": now(), "token": token}),
                    );
                }
            }
        })
        .register();
    let core = conn.core.clone();
    let timer = conn.main_loop.loop_().add_timer(move |_| {
        let Some(token) = fs::read_to_string(&request)
            .ok()
            .and_then(|t| t.trim().parse::<u64>().ok())
        else {
            return;
        };
        if token > answered.get() {
            answered.set(token);
            if let Ok(seq) = core.sync(0) {
                pending.borrow_mut().insert(seq.seq(), token);
            }
        }
    });
    let tick = Duration::from_millis(10);
    timer
        .update_timer(Some(tick), Some(tick))
        .into_result()
        .map_err(|e| e.to_string())?;
    conn.main_loop.run();
    Err("disconnected from PipeWire".into())
}

fn format_pod() -> Vec<u8> {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::S16LE);
    info.set_rate(RATE);
    info.set_channels(1);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    info.set_position(position);
    spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(spa::pod::Object {
            type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
            id: spa::param::ParamType::EnumFormat.as_raw(),
            properties: info.into(),
        }),
    )
    .expect("format pod")
    .0
    .into_inner()
}

/// A capture stream and its listener.
type Capture = (StreamRc, Box<dyn std::any::Any>);

struct Recorder {
    pcm: File,
    index: File,
}

fn record(socket: &Path, target: &str, out: &Path) -> Result<(), String> {
    let conn = connect(socket)?;
    let open = |name: &str| {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(out.join(name))
            .map_err(|e| e.to_string())
    };
    let files = Rc::new(RefCell::new(Recorder {
        pcm: open("pcm")?,
        index: open("index.jsonl")?,
    }));
    let registry = conn.core.get_registry_rc().map_err(|e| e.to_string())?;
    let stream: Rc<RefCell<Option<Capture>>> = Rc::default();
    let nodes: Rc<RefCell<HashMap<u32, String>>> = Rc::default();
    let core = conn.core.clone();
    let target = target.to_owned();
    let _registry = registry
        .add_listener_local()
        .global({
            let (files, stream, nodes) = (files.clone(), stream.clone(), nodes.clone());
            move |global| {
                let Some(props) = global.props else { return };
                match global.type_ {
                    ObjectType::Node => {
                        if let Some(name) = props.get("node.name") {
                            nodes.borrow_mut().insert(global.id, name.to_owned());
                            if name == target.as_str() && stream.borrow().is_none() {
                                let sink = props.get("media.class") == Some("Audio/Sink");
                                match capture(&core, &target, sink, &files) {
                                    Ok(s) => *stream.borrow_mut() = Some(s),
                                    Err(e) => eprintln!("lt-e2e-probe: capture: {e}"),
                                }
                            }
                        }
                    }
                    ObjectType::Link => {
                        let ours = stream.borrow().as_ref().map(|(s, _)| s.node_id());
                        let input = props.get("link.input.node").and_then(|v| v.parse().ok());
                        let output: Option<u32> =
                            props.get("link.output.node").and_then(|v| v.parse().ok());
                        if ours.is_some() && ours == input {
                            let peer = output.and_then(|id| nodes.borrow().get(&id).cloned());
                            if peer.as_deref() == Some(target.as_str()) {
                                line(
                                    &mut files.borrow_mut().index,
                                    &json!({"event": "linked", "t": now(), "peer": peer}),
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
        })
        .global_remove({
            let nodes = nodes.clone();
            move |id| {
                nodes.borrow_mut().remove(&id);
            }
        })
        .register();
    conn.main_loop.run();
    Err("disconnected from PipeWire".into())
}

fn capture(
    core: &pw::core::CoreRc,
    target: &str,
    sink: bool,
    files: &Rc<RefCell<Recorder>>,
) -> Result<Capture, pw::Error> {
    let mut props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::NODE_NAME => "e2e-recorder",
        *pw::keys::TARGET_OBJECT => target,
        "node.dont-reconnect" => "true",
        "node.dont-fallback" => "true",
        "node.dont-move" => "true",
    };
    if sink {
        props.insert(*pw::keys::STREAM_CAPTURE_SINK, "true");
    }
    let stream = StreamRc::new(core.clone(), "e2e-recorder", props)?;
    let (state_files, data_files) = (files.clone(), files.clone());
    let listener = stream
        .add_local_listener_with_user_data(())
        .state_changed(move |_, (), _, state| {
            let state = match state {
                StreamState::Error(e) => format!("error: {e}"),
                other => format!("{other:?}").to_lowercase(),
            };
            line(
                &mut state_files.borrow_mut().index,
                &json!({"event": "state", "t": now(), "state": state}),
            );
        })
        .process(move |stream, ()| {
            let t = now();
            // Graph time of the buffer's end (cycle time minus capture delay) and graph
            // position in frames of `RATE`.
            let (graph_t, pos) = match stream.time() {
                Ok(tm) if tm.now() > 0 && tm.rate().denom > 0 => {
                    let rate_num = u128::from(tm.rate().num);
                    let rate_denom = u128::from(tm.rate().denom);
                    let delay_ticks = tm.delay().max(0) as u128;
                    let delay_ns = (delay_ticks * 1_000_000_000 * rate_num / rate_denom) as u64;
                    let pos =
                        (u128::from(tm.ticks()) * u128::from(RATE) * rate_num / rate_denom) as u64;
                    let graph_t = (tm.now() as u64).saturating_sub(delay_ns);
                    (Some(graph_t), Some(pos))
                }
                _ => (None, None),
            };
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let Some(data) = buffer.datas_mut().first_mut() else {
                return;
            };
            let (offset, size) = (data.chunk().offset() as usize, data.chunk().size() as usize);
            let Some(bytes) = data.data() else { return };
            let end = (offset + size).min(bytes.len());
            let valid = &bytes[offset.min(end)..end];
            let mut files = data_files.borrow_mut();
            files.pcm.write_all(valid).expect("write PCM");
            line(
                &mut files.index,
                &json!({
                    "event": "buffer",
                    "t": t,
                    "frames": valid.len() / 2,
                    "graph_t": graph_t,
                    "pos": pos,
                }),
            );
        })
        .register()?;
    let pod = format_pod();
    let mut params = [Pod::from_bytes(&pod).expect("valid pod")];
    stream.connect(
        spa::utils::Direction::Input,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;
    Ok((stream, Box::new(listener)))
}
