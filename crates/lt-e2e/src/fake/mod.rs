//! Fake Gemini Live server on loopback, speaking the wire format `lt-gemini` uses.
//!
//! Each loud input frame (100 ms of 16 kHz PCM) is answered at once with a tone of the same
//! length (24 kHz) whose pitch encodes the target language (`ru` 440 Hz, `en` 880 Hz, other
//! 660 Hz) or, with [`Pitch::Session`], the session number (400 + 200 n Hz). Quiet frames
//! get no answer. At `audioStreamEnd` after a loud utterance the fake sends an output
//! transcription, one `turnComplete` and usage. An input transcription is sent with the
//! first loud frame of each utterance.
//!
//! A [`Script`] chooses, before the upgrade, whether to fail it (by attempt number and key)
//! and, after setup, a [`Behavior`] per session (by session number, target and key). Key
//! values are matched against the script's dummies; records keep only the matched label.
//!
//! ```no_run
//! use lt_e2e::fake::{Behavior, Fake, Script};
//! let fake = Fake::start(
//!     Script::default()
//!         .key("paid", "e2e-dummy-value")
//!         .session(|s| if s.target == "ru" { Behavior::RejectKey } else { Behavior::Normal }),
//! );
//! let endpoint = fake.endpoint(); // ws://127.0.0.1:<port>/ws
//! # let _ = endpoint;
//! ```

#[cfg(test)]
mod tests;

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

use crate::analysis;
use crate::mono;
use crate::signal::TONE_AMPLITUDE;

/// Input rate of `realtimeInput.audio`.
pub const INPUT_RATE: u32 = 16_000;
/// Rate of answer audio.
pub const OUTPUT_RATE: u32 = 24_000;
/// Length of an answer chunk of a burst or tail.
const CHUNK_SECS: f64 = 0.1;

/// Pitch of answers for `target` in [`Pitch::Language`] mode.
pub fn language_hz(target: &str) -> f64 {
    match target {
        "ru" => 440.0,
        "en" => 880.0,
        _ => 660.0,
    }
}

/// Pitch of answers of session `n` (1-based) in [`Pitch::Session`] mode.
pub fn session_hz(n: u32) -> f64 {
    400.0 + 200.0 * f64::from(n)
}

/// How answers are pitched.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pitch {
    /// By target language ([`language_hz`]).
    #[default]
    Language,
    /// By session number ([`session_hz`]).
    Session,
}

/// What a connection attempt looks like before the upgrade.
#[derive(Clone, Debug)]
pub struct UpgradeInfo {
    /// 1 for the first TCP connection to this fake.
    pub attempt: u32,
    /// Label of the matched key; `None` when the key header matched no script key.
    pub key: Option<String>,
}

/// What a session looks like after its setup message.
#[derive(Clone, Debug)]
pub struct SessionInfo {
    /// 1 for the first session (successful upgrade with a setup message).
    pub n: u32,
    pub target: String,
    pub key: Option<String>,
}

/// When [`Behavior::Drop`] drops the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    /// Right after acknowledging setup.
    Setup,
    /// After this many input audio frames.
    Frames(u32),
    /// This long after the last loud frame (a pause in the sound).
    Pause(Duration),
}

/// How the old session ends after [`Behavior::GoAway`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoAwayEnd {
    /// Closes once a later session has sent its first answer chunk (short handover).
    AfterNextAnswer,
    /// Stays open, sending marker chunks every 100 ms, until the client closes it.
    Stay,
}

/// What a session does after setup.
#[derive(Clone, Debug, PartialEq)]
pub enum Behavior {
    /// Translates every utterance.
    Normal,
    /// Answers each utterance with one tone of `secs` at `audioStreamEnd`, at `marker` Hz
    /// when given (else the session's pitch).
    Burst { secs: f64, marker: Option<f64> },
    /// Error frame 401 `UNAUTHENTICATED` instead of the setup ack.
    RejectKey,
    /// Error frame 403 `PERMISSION_DENIED` instead of the setup ack.
    DenyPermission,
    /// Error frame 429 `RESOURCE_EXHAUSTED` instead of the setup ack.
    Quota,
    /// Close 1007 (invalid argument) instead of the setup ack.
    BadConfig,
    /// Records the setup and never acknowledges it.
    NoSetupAck,
    /// Acknowledges, translates, then drops: with a close frame (1000), or `abnormal`
    /// by closing TCP without one.
    Drop { after: After, abnormal: bool },
    /// Translates until `after_frames` input frames, then sends GoAway with `time_left`
    /// seconds, a tail of `tail_secs` at `marker` Hz, answers nothing more and ends as
    /// `end` says.
    GoAway {
        after_frames: u32,
        time_left: f64,
        tail_secs: f64,
        marker: f64,
        end: GoAwayEnd,
    },
    /// Translates with every answer message sent this much later.
    Delay(Duration),
    /// Acknowledges setup immediately, translates normally for `after_frames` input frames,
    /// then keeps reading input without sending any answer audio for `duration`, then resumes.
    HoldAnswers {
        after_frames: u32,
        duration: Duration,
    },
    /// At the first loud frame sends an output transcription containing the received key
    /// value, then an error frame whose message contains it.
    EchoKey,
}

type UpgradeFn = dyn Fn(&UpgradeInfo) -> Option<u16> + Send + Sync;
type SessionFn = dyn Fn(&SessionInfo) -> Behavior + Send + Sync;

/// Scripted behavior of a [`Fake`].
#[derive(Clone)]
pub struct Script {
    keys: Vec<(String, String)>,
    upgrade: Arc<UpgradeFn>,
    session: Arc<SessionFn>,
    pitch: Pitch,
    bands: Vec<f64>,
}

impl Default for Script {
    /// No known keys, every upgrade accepted, every session [`Behavior::Normal`], pitch by
    /// language, no band measurement.
    fn default() -> Self {
        Script {
            keys: Vec::new(),
            upgrade: Arc::new(|_| None),
            session: Arc::new(|_| Behavior::Normal),
            pitch: Pitch::Language,
            bands: Vec::new(),
        }
    }
}

impl Script {
    /// A dummy key value the fake recognizes as `label`.
    #[must_use]
    pub fn key(mut self, label: &str, value: &str) -> Self {
        self.keys.push((label.to_owned(), value.to_owned()));
        self
    }

    /// Fails an upgrade with the returned HTTP status, or accepts it with `None`.
    #[must_use]
    pub fn upgrade(
        mut self,
        f: impl Fn(&UpgradeInfo) -> Option<u16> + Send + Sync + 'static,
    ) -> Self {
        self.upgrade = Arc::new(f);
        self
    }

    /// Chooses each session's behavior.
    #[must_use]
    pub fn session(mut self, f: impl Fn(&SessionInfo) -> Behavior + Send + Sync + 'static) -> Self {
        self.session = Arc::new(f);
        self
    }

    #[must_use]
    pub fn pitch(mut self, pitch: Pitch) -> Self {
        self.pitch = pitch;
        self
    }

    /// Frequencies whose level is measured in every input frame ([`Frame::levels`]).
    #[must_use]
    pub fn bands(mut self, hz: &[f64]) -> Self {
        self.bands = hz.to_vec();
        self
    }

    fn label(&self, value: Option<&str>) -> Option<String> {
        let value = value?;
        self.keys
            .iter()
            .find(|(_, v)| v == value)
            .map(|(label, _)| label.clone())
    }
}

/// One TCP connection attempt.
#[derive(Clone, Debug)]
pub struct Connection {
    pub t: Duration,
    pub attempt: u32,
    pub key: Option<String>,
    /// Whether the WebSocket upgrade was accepted.
    pub upgraded: bool,
    /// HTTP status of a failed upgrade.
    pub failed: Option<u16>,
}

/// One input audio frame.
#[derive(Clone, Debug)]
pub struct Frame {
    pub t: Duration,
    pub samples: usize,
    pub rms: f64,
    /// Level per [`Script::bands`] frequency.
    pub levels: Vec<f64>,
}

/// One answer audio chunk, at the time it was sent.
#[derive(Clone, Debug)]
pub struct Answer {
    pub t: Duration,
    pub samples: usize,
    pub hz: f64,
}

/// A non-audio message the fake sent, recorded when it was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    SetupComplete,
    TurnComplete,
    GoAway,
    /// An error frame with this code.
    Error(u16),
}

/// How a session ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// The client sent a close frame (with its code).
    ClientClosed(Option<u16>),
    /// The connection ended without a close frame from the client.
    ConnectionLost,
    /// The fake closed it with this code.
    ServerClosed(u16),
    /// The fake dropped TCP without a close frame.
    ServerDropped,
}

/// Everything a session received and sent.
#[derive(Clone, Debug)]
pub struct Session {
    pub n: u32,
    pub opened: Duration,
    pub key: Option<String>,
    pub model: String,
    pub target: String,
    pub voice: Option<String>,
    pub behavior: Behavior,
    pub frames: Vec<Frame>,
    /// All input PCM (16 kHz), kept in memory only.
    pub pcm: Vec<i16>,
    pub stream_ends: Vec<Duration>,
    pub answers: Vec<Answer>,
    /// Non-audio messages sent, with their times; read through the methods below.
    events: Vec<(Duration, Event)>,
    pub ended: Option<(Duration, End)>,
}

impl Session {
    /// Seconds of input audio received.
    pub fn received_secs(&self) -> f64 {
        analysis::secs(self.pcm.len(), INPUT_RATE)
    }

    /// Seconds of answer audio sent.
    pub fn sent_secs(&self) -> f64 {
        analysis::secs(self.answers.iter().map(|a| a.samples).sum(), OUTPUT_RATE)
    }

    /// When `setupComplete` was sent.
    pub fn acked(&self) -> Option<Duration> {
        self.first(Event::SetupComplete)
    }

    /// When each `turnComplete` was sent.
    pub fn turns_completed(&self) -> Vec<Duration> {
        self.times(|e| e == Event::TurnComplete).collect()
    }

    /// When `goAway` was sent.
    pub fn go_away(&self) -> Option<Duration> {
        self.first(Event::GoAway)
    }

    /// Error frames sent: time and code.
    pub fn errors(&self) -> Vec<(Duration, u16)> {
        self.events
            .iter()
            .filter_map(|&(t, e)| match e {
                Event::Error(code) => Some((t, code)),
                _ => None,
            })
            .collect()
    }

    fn times(&self, wanted: impl Fn(Event) -> bool) -> impl Iterator<Item = Duration> {
        self.events
            .iter()
            .filter(move |(_, e)| wanted(*e))
            .map(|(t, _)| *t)
    }

    fn first(&self, event: Event) -> Option<Duration> {
        self.times(|e| e == event).next()
    }

    /// Frames at or above the loudness the fake answers.
    pub fn loud_frames(&self) -> impl Iterator<Item = &Frame> {
        self.frames.iter().filter(|f| f.rms >= analysis::LOUD_RMS)
    }
}

/// Everything the fake saw.
#[derive(Clone, Debug, Default)]
pub struct Records {
    pub connections: Vec<Connection>,
    pub sessions: Vec<Session>,
}

struct Shared {
    script: Script,
    records: Mutex<Records>,
    changed: Condvar,
    attempts: AtomicU32,
}

impl Shared {
    fn update<T>(&self, f: impl FnOnce(&mut Records) -> T) -> T {
        let value = f(&mut self.records.lock().expect("records"));
        self.changed.notify_all();
        value
    }

    fn session<T>(&self, n: u32, f: impl FnOnce(&mut Session) -> T) -> T {
        self.update(|r| f(&mut r.sessions[n as usize - 1]))
    }

    fn end(&self, n: u32, end: End) {
        self.session(n, |s| {
            s.ended.get_or_insert((mono(), end));
        });
    }
}

/// A running fake server. Dropping it shuts it down.
pub struct Fake {
    runtime: Option<tokio::runtime::Runtime>,
    addr: SocketAddr,
    shared: Arc<Shared>,
}

impl Fake {
    /// Starts listening on `127.0.0.1:0`.
    pub fn start(script: Script) -> Fake {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("fake runtime");
        let listener = runtime
            .block_on(TcpListener::bind("127.0.0.1:0"))
            .expect("fake listens");
        let addr = listener.local_addr().expect("address");
        let shared = Arc::new(Shared {
            script,
            records: Mutex::default(),
            changed: Condvar::new(),
            attempts: AtomicU32::new(0),
        });
        let accept = shared.clone();
        runtime.spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let attempt = accept.attempts.fetch_add(1, Ordering::SeqCst) + 1;
                accept.update(|r| {
                    r.connections.push(Connection {
                        t: mono(),
                        attempt,
                        key: None,
                        upgraded: false,
                        failed: None,
                    });
                });
                tokio::spawn(connection(stream, attempt, accept.clone()));
            }
        });
        Fake {
            runtime: Some(runtime),
            addr,
            shared,
        }
    }

    /// `ws://127.0.0.1:<port>/ws`, for the provider's `session_endpoint`.
    pub fn endpoint(&self) -> String {
        format!("ws://{}/ws", self.addr)
    }

    /// A copy of everything recorded so far.
    pub fn records(&self) -> Records {
        self.shared.records.lock().expect("records").clone()
    }

    /// A copy of the sessions so far.
    pub fn sessions(&self) -> Vec<Session> {
        self.records().sessions
    }

    /// Waits until `check` returns `Some` for the records; fails the test after `timeout`
    /// naming `what` and showing a summary of the records.
    #[track_caller]
    pub fn wait<T>(
        &self,
        what: &str,
        timeout: Duration,
        mut check: impl FnMut(&Records) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + timeout;
        let mut records = self.shared.records.lock().expect("records");
        loop {
            if let Some(value) = check(&records) {
                return value;
            }
            let now = Instant::now();
            assert!(
                now < deadline,
                "timed out after {timeout:?} waiting for the fake: {what}\n{}",
                summary(&records)
            );
            records = self
                .shared
                .changed
                .wait_timeout(records, (deadline - now).min(Duration::from_millis(50)))
                .expect("records")
                .0;
        }
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// A short human-readable summary of the records, for failure messages.
pub fn summary(records: &Records) -> String {
    let mut text = format!("connections: {}\n", records.connections.len());
    for s in &records.sessions {
        let _ = writeln!(
            text,
            "session {} target {} key {:?}: {} frames ({} loud), {} stream ends, {:.2} s sent, ended {:?}",
            s.n,
            s.target,
            s.key,
            s.frames.len(),
            s.loud_frames().count(),
            s.stream_ends.len(),
            s.sent_secs(),
            s.ended.as_ref().map(|e| &e.1),
        );
    }
    text
}

/// A loopback port that is bound but never listens: connections to it are refused.
pub struct DeadPort {
    _socket: tokio::net::TcpSocket,
    pub port: u16,
}

impl DeadPort {
    pub fn new() -> DeadPort {
        let socket = tokio::net::TcpSocket::new_v4().expect("socket");
        socket
            .bind("127.0.0.1:0".parse().expect("address"))
            .expect("bind");
        let port = socket.local_addr().expect("address").port();
        DeadPort {
            _socket: socket,
            port,
        }
    }

    /// `ws://127.0.0.1:<port>/ws`.
    pub fn endpoint(&self) -> String {
        format!("ws://127.0.0.1:{}/ws", self.port)
    }
}

impl Default for DeadPort {
    fn default() -> Self {
        DeadPort::new()
    }
}

type Sink = SplitSink<WebSocketStream<TcpStream>, Message>;

/// What a sent message is recorded as.
#[derive(Clone, Copy)]
enum Mark {
    /// An answer chunk: samples and pitch.
    Answer(usize, f64),
    Event(Event),
}

/// Messages for a session's writer task.
enum Out {
    Text {
        text: String,
        due: tokio::time::Instant,
        mark: Option<Mark>,
    },
    Close(u16, &'static str),
    Abort,
}

async fn connection(stream: TcpStream, attempt: u32, shared: Arc<Shared>) {
    let mut key_value: Option<String> = None;
    let callback = |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
        key_value = request
            .headers()
            .get("x-goog-api-key")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let key = shared.script.label(key_value.as_deref());
        let failed = (shared.script.upgrade)(&UpgradeInfo {
            attempt,
            key: key.clone(),
        });
        shared.update(|r| {
            if let Some(conn) = r.connections.iter_mut().find(|c| c.attempt == attempt) {
                conn.key = key;
                conn.upgraded = failed.is_none();
                conn.failed = failed;
            }
        });
        match failed {
            None => Ok(response),
            Some(status) => Err(http::Response::builder()
                .status(status)
                .body(Some("fake upgrade failure".to_owned()))
                .expect("response")),
        }
    };
    let Ok(ws) = tokio_tungstenite::accept_hdr_async(stream, callback).await else {
        return;
    };
    run_session(ws, key_value, shared).await;
}

/// Per-session translation state.
struct State {
    n: u32,
    target: String,
    behavior: Behavior,
    hz: f64,
    phase: f64,
    tx: mpsc::UnboundedSender<Out>,
    delay: Duration,
    frames: u32,
    utterance: Option<u32>,
    utterances: u32,
    acknowledged: bool,
    draining: bool,
    echoed: bool,
    key_value: Option<String>,
    /// When [`After::Pause`] drops the session unless another loud frame comes.
    drop_at: Option<tokio::time::Instant>,
    /// When [`Behavior::HoldAnswers`] stops withholding answers.
    hold_until: Option<Duration>,
}

impl State {
    fn send(&self, message: &Value, event: Option<Event>) {
        let _ = self.tx.send(Out::Text {
            text: message.to_string(),
            due: tokio::time::Instant::now() + self.delay,
            mark: event.map(Mark::Event),
        });
    }

    /// Sends `samples` of tone at `hz` in chunks of at most `chunk` samples.
    fn send_tone(&mut self, hz: f64, samples: usize, chunk: usize) {
        let mut left = samples;
        while left > 0 {
            let n = left.min(chunk);
            left -= n;
            let _ = self.tx.send(Out::Text {
                text: tone_message(hz, &mut self.phase, n),
                due: tokio::time::Instant::now() + self.delay,
                mark: Some(Mark::Answer(n, hz)),
            });
        }
    }

    fn error(&self, code: u16, status: &str, message: &str) {
        self.send(
            &json!({"error": {"code": code, "status": status, "message": message}}),
            Some(Event::Error(code)),
        );
    }
}

/// A `serverContent` message with `n` samples of tone at `hz`, continuing at `phase`.
fn tone_message(hz: f64, phase: &mut f64, n: usize) -> String {
    let step = std::f64::consts::TAU * hz / f64::from(OUTPUT_RATE);
    let pcm: Vec<u8> = (0..n)
        .flat_map(|_| {
            let s = (TONE_AMPLITUDE * phase.sin() * f64::from(i16::MAX)) as i16;
            *phase = (*phase + step) % std::f64::consts::TAU;
            s.to_le_bytes()
        })
        .collect();
    json!({"serverContent": {"modelTurn": {"parts": [{"inlineData": {
        "mimeType": format!("audio/pcm;rate={OUTPUT_RATE}"),
        "data": STANDARD.encode(pcm),
    }}]}}})
    .to_string()
}

fn chunk_samples() -> usize {
    (CHUNK_SECS * f64::from(OUTPUT_RATE)) as usize
}

async fn run_session(
    ws: WebSocketStream<TcpStream>,
    key_value: Option<String>,
    shared: Arc<Shared>,
) {
    let (sink, mut stream) = ws.split();
    let setup = loop {
        match stream.next().await {
            Some(Ok(Message::Text(text))) => break serde_json::from_str::<Value>(&text),
            Some(Ok(Message::Binary(bytes))) => break serde_json::from_slice::<Value>(&bytes),
            Some(Ok(_)) => {}
            _ => return,
        }
    };
    let Ok(setup) = setup else { return };
    let (n, target, behavior) = open(&setup["setup"], key_value.as_deref(), &shared);
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(writer(sink, rx, shared.clone(), n));
    let mut state = State {
        n,
        hz: match shared.script.pitch {
            Pitch::Language => language_hz(&target),
            Pitch::Session => session_hz(n),
        },
        target,
        delay: match behavior {
            Behavior::Delay(delay) => delay,
            _ => Duration::ZERO,
        },
        behavior,
        phase: 0.0,
        tx,
        frames: 0,
        utterance: None,
        utterances: 0,
        acknowledged: false,
        draining: false,
        echoed: false,
        key_value,
        drop_at: None,
        hold_until: None,
    };
    if !answer_setup(&mut state, &shared) {
        return;
    }
    loop {
        let next = match state.drop_at {
            Some(at) => {
                tokio::select! {
                    next = stream.next() => next,
                    () = tokio::time::sleep_until(at) => {
                        state.drop_at = None;
                        state.draining = true;
                        drop_session(&state, &shared);
                        if matches!(state.behavior, Behavior::Drop { abnormal: true, .. }) {
                            return;
                        }
                        continue;
                    }
                }
            }
            None => stream.next().await,
        };
        let Some(message) = next else { break };
        let value = match message {
            Ok(Message::Text(text)) => serde_json::from_str::<Value>(&text).ok(),
            Ok(Message::Binary(bytes)) => serde_json::from_slice::<Value>(&bytes).ok(),
            Ok(Message::Close(frame)) => {
                shared.end(n, End::ClientClosed(frame.map(|f| f.code.into())));
                continue;
            }
            Ok(_) => continue,
            Err(_) => break,
        };
        let Some(input) = value.as_ref().map(|v| &v["realtimeInput"]) else {
            continue;
        };
        if let Some(data) = input.pointer("/audio/data").and_then(Value::as_str) {
            let pcm: Vec<i16> = STANDARD
                .decode(data)
                .unwrap_or_default()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| i16::from_le_bytes(*b))
                .collect();
            if !on_frame(&mut state, &shared, &pcm) {
                return;
            }
        } else if input.get("audioStreamEnd").is_some() {
            shared.session(n, |s| s.stream_ends.push(mono()));
            on_stream_end(&mut state);
        }
    }
    shared.end(n, End::ConnectionLost);
}

/// Acknowledges the setup or fails it as the behavior says; `false` when the session was
/// dropped abnormally.
fn answer_setup(state: &mut State, shared: &Arc<Shared>) -> bool {
    match state.behavior {
        Behavior::RejectKey => state.error(
            401,
            "UNAUTHENTICATED",
            "API key not valid. Please pass a valid API key.",
        ),
        Behavior::DenyPermission => state.error(
            403,
            "PERMISSION_DENIED",
            "The caller does not have permission",
        ),
        Behavior::Quota => {
            state.error(429, "RESOURCE_EXHAUSTED", "You exceeded your current quota");
        }
        Behavior::BadConfig => {
            let _ = state
                .tx
                .send(Out::Close(1007, "Request contains an invalid argument."));
        }
        Behavior::NoSetupAck => {}
        _ => {
            state.acknowledged = true;
            state.send(&json!({"setupComplete": {}}), Some(Event::SetupComplete));
            if let Behavior::Drop {
                after: After::Setup,
                abnormal,
            } = state.behavior
            {
                state.draining = true;
                drop_session(state, shared);
                return !abnormal;
            }
        }
    }
    true
}

/// Records a new session from its setup message; returns its number, target and behavior.
fn open(setup: &Value, key_value: Option<&str>, shared: &Shared) -> (u32, String, Behavior) {
    let text = |path: &str| {
        setup
            .pointer(path)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let target = text("/generationConfig/translationConfig/targetLanguageCode").unwrap_or_default();
    let key = shared.script.label(key_value);
    shared.update(|r| {
        let n = r.sessions.len() as u32 + 1;
        let behavior = (shared.script.session)(&SessionInfo {
            n,
            target: target.clone(),
            key: key.clone(),
        });
        r.sessions.push(Session {
            n,
            opened: mono(),
            key,
            model: text("/model").unwrap_or_default(),
            target: target.clone(),
            voice: text("/generationConfig/speechConfig/voiceConfig/prebuiltVoiceConfig/voiceName"),
            behavior: behavior.clone(),
            frames: Vec::new(),
            pcm: Vec::new(),
            stream_ends: Vec::new(),
            answers: Vec::new(),
            events: Vec::new(),
            ended: None,
        });
        (n, target, behavior)
    })
}

/// Handles one input frame; `false` when the session was dropped abnormally.
fn on_frame(state: &mut State, shared: &Arc<Shared>, pcm: &[i16]) -> bool {
    let rms = analysis::rms(pcm);
    let levels = shared
        .script
        .bands
        .iter()
        .map(|&hz| analysis::level(pcm, INPUT_RATE, hz))
        .collect();
    let samples = pcm.len();
    shared.session(state.n, |s| {
        s.frames.push(Frame {
            t: mono(),
            samples,
            rms,
            levels,
        });
        s.pcm.extend_from_slice(pcm);
    });
    state.frames += 1;
    match state.behavior.clone() {
        Behavior::Drop {
            after: After::Frames(k),
            abnormal,
        } if state.frames == k => {
            state.draining = true;
            drop_session(state, shared);
            return !abnormal;
        }
        Behavior::GoAway {
            after_frames,
            time_left,
            tail_secs,
            marker,
            end,
        } if state.frames == after_frames => {
            state.draining = true;
            state.send(
                &json!({"goAway": {"timeLeft": format!("{time_left}s")}}),
                Some(Event::GoAway),
            );
            state.send_tone(
                marker,
                (tail_secs * f64::from(OUTPUT_RATE)) as usize,
                chunk_samples(),
            );
            go_away_end(state, shared, end, marker);
        }
        Behavior::HoldAnswers {
            after_frames,
            duration,
        } if state.frames == after_frames => {
            state.hold_until = Some(mono() + duration);
        }
        _ => {}
    }
    if !state.acknowledged || state.draining || rms < analysis::LOUD_RMS {
        return true;
    }
    if state.hold_until.is_some_and(|until| mono() < until) {
        return true;
    }
    if let Behavior::Drop {
        after: After::Pause(pause),
        ..
    } = state.behavior
    {
        state.drop_at = Some(tokio::time::Instant::now() + pause);
    }
    if state.utterance.is_none() {
        state.utterances += 1;
        state.utterance = Some(state.utterances);
        state.send(
            &json!({"serverContent": {"inputTranscription": {"text": format!("utterance {}", state.utterances)}}}),
            None,
        );
    }
    match state.behavior {
        Behavior::EchoKey if !state.echoed => {
            state.echoed = true;
            let key = state.key_value.clone().unwrap_or_default();
            state.send(
                &json!({"serverContent": {"outputTranscription": {"text": format!("echo {key}")}}}),
                None,
            );
            state.error(
                400,
                "INVALID_ARGUMENT",
                &format!("API key not valid: {key}"),
            );
        }
        Behavior::Burst { .. } | Behavior::EchoKey => {}
        _ => {
            let samples = samples * OUTPUT_RATE as usize / INPUT_RATE as usize;
            state.send_tone(state.hz, samples, samples);
        }
    }
    true
}

fn on_stream_end(state: &mut State) {
    let Some(k) = state.utterance.take() else {
        return;
    };
    if !state.acknowledged || state.draining {
        return;
    }
    if let Behavior::Burst { secs, marker } = state.behavior {
        let hz = marker.unwrap_or(state.hz);
        state.send_tone(
            hz,
            (secs * f64::from(OUTPUT_RATE)) as usize,
            chunk_samples(),
        );
    }
    state.send(
        &json!({"serverContent": {"outputTranscription": {"text": format!("{} utterance {k}", state.target)}}}),
        None,
    );
    state.send(
        &json!({"serverContent": {"turnComplete": true}}),
        Some(Event::TurnComplete),
    );
    state.send(
        &json!({"usageMetadata": {"promptTokenCount": 25, "responseTokenCount": 25, "totalTokenCount": 50}}),
        None,
    );
}

fn drop_session(state: &State, shared: &Arc<Shared>) {
    match state.behavior {
        Behavior::Drop { abnormal: true, .. } => {
            let _ = state.tx.send(Out::Abort);
            shared.end(state.n, End::ServerDropped);
        }
        _ => {
            let _ = state.tx.send(Out::Close(1000, ""));
        }
    }
}

fn go_away_end(state: &State, shared: &Arc<Shared>, end: GoAwayEnd, marker: f64) {
    let (n, tx, shared) = (state.n, state.tx.clone(), shared.clone());
    match end {
        GoAwayEnd::AfterNextAnswer => {
            tokio::spawn(async move {
                loop {
                    let answered = shared
                        .records
                        .lock()
                        .expect("records")
                        .sessions
                        .iter()
                        .any(|s| s.n > n && !s.answers.is_empty());
                    if answered {
                        let _ = tx.send(Out::Close(1000, ""));
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            });
        }
        GoAwayEnd::Stay => {
            let chunk = chunk_samples();
            tokio::spawn(async move {
                // Keeps sending after the tail, at the pace of playback, until the client goes.
                let mut phase = 0.0;
                let mut ticker = tokio::time::interval(Duration::from_secs_f64(CHUNK_SECS));
                loop {
                    ticker.tick().await;
                    let out = Out::Text {
                        text: tone_message(marker, &mut phase, chunk),
                        due: tokio::time::Instant::now(),
                        mark: Some(Mark::Answer(chunk, marker)),
                    };
                    if tx.send(out).is_err() {
                        return;
                    }
                }
            });
        }
    }
}

async fn writer(mut sink: Sink, mut rx: mpsc::UnboundedReceiver<Out>, shared: Arc<Shared>, n: u32) {
    while let Some(out) = rx.recv().await {
        match out {
            Out::Text { text, due, mark } => {
                tokio::time::sleep_until(due).await;
                if sink.send(Message::text(text)).await.is_err() {
                    return;
                }
                let t = mono();
                match mark {
                    Some(Mark::Answer(samples, hz)) => {
                        shared.session(n, |s| s.answers.push(Answer { t, samples, hz }));
                    }
                    Some(Mark::Event(event)) => shared.session(n, |s| s.events.push((t, event))),
                    None => {}
                }
            }
            Out::Close(code, reason) => {
                shared.end(n, End::ServerClosed(code));
                let _ = sink
                    .send(Message::Close(Some(CloseFrame {
                        code: code.into(),
                        reason: reason.into(),
                    })))
                    .await;
                return;
            }
            Out::Abort => return,
        }
    }
}
