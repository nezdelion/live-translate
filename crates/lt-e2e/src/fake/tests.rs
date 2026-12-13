//! The fake checked with a small local client, independent of `lt`.

use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::*;

const KEY: &str = "e2e-dummy-fake-test";

#[derive(Debug)]
enum Msg {
    Json(Value),
    Close(Option<u16>),
    /// Connection ended without a close frame.
    Gone,
}

struct Client {
    rt: tokio::runtime::Runtime,
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

fn connect(fake: &Fake, key: &str) -> Result<Client, tungstenite::Error> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut request = fake.endpoint().into_client_request().unwrap();
    request
        .headers_mut()
        .insert("x-goog-api-key", key.parse().unwrap());
    let (ws, _) = rt.block_on(tokio_tungstenite::connect_async(request))?;
    Ok(Client { rt, ws })
}

impl Client {
    fn send(&mut self, value: &Value) {
        self.rt
            .block_on(self.ws.send(Message::text(value.to_string())))
            .unwrap();
    }

    fn setup(&mut self, target: &str) {
        self.send(&json!({"setup": {
            "model": "models/gemini-4-live-translate",
            "generationConfig": {"responseModalities": ["AUDIO"],
                "translationConfig": {"targetLanguageCode": target, "echoTargetLanguage": false}},
            "inputAudioTranscription": {}, "outputAudioTranscription": {},
        }}));
    }

    fn audio(&mut self, pcm: &[i16]) {
        let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        self.send(&json!({"realtimeInput": {"audio": {
            "data": STANDARD.encode(bytes), "mimeType": "audio/pcm;rate=16000"}}}));
    }

    fn end(&mut self) {
        self.send(&json!({"realtimeInput": {"audioStreamEnd": true}}));
    }

    fn close(&mut self) {
        self.rt.block_on(self.ws.close(None)).unwrap();
    }

    /// The next message, or `None` after `timeout` without one.
    fn recv(&mut self, timeout: Duration) -> Option<Msg> {
        let next = self
            .rt
            .block_on(async { tokio::time::timeout(timeout, self.ws.next()).await });
        match next.ok()? {
            Some(Ok(Message::Text(text))) => Some(Msg::Json(serde_json::from_str(&text).unwrap())),
            Some(Ok(Message::Close(frame))) => Some(Msg::Close(frame.map(|f| f.code.into()))),
            Some(Ok(other)) => panic!("unexpected {other:?}"),
            Some(Err(_)) | None => Some(Msg::Gone),
        }
    }

    /// Messages until none arrives for `quiet` or the connection ends.
    fn drain(&mut self, quiet: Duration) -> Vec<Msg> {
        let mut msgs = Vec::new();
        while let Some(msg) = self.recv(quiet) {
            let last = matches!(msg, Msg::Close(_) | Msg::Gone);
            msgs.push(msg);
            if last {
                break;
            }
        }
        msgs
    }
}

fn tone(hz: f64, n: usize) -> Vec<i16> {
    crate::Signal::new()
        .tone(hz, n as f64 / 48_000.0)
        .samples()
        .to_vec()
}

/// 100 ms of loud 300 Hz input at 16 kHz.
fn loud() -> Vec<i16> {
    tone(300.0, 4800).into_iter().step_by(3).collect()
}

fn quiet() -> Vec<i16> {
    vec![0; 1600]
}

/// Samples of an audio message.
fn audio_of(msg: &Msg) -> Option<Vec<i16>> {
    let Msg::Json(v) = msg else { return None };
    let part = v.pointer("/serverContent/modelTurn/parts/0/inlineData")?;
    assert_eq!(part["mimeType"], "audio/pcm;rate=24000");
    let bytes = STANDARD.decode(part["data"].as_str()?).unwrap();
    Some(
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect(),
    )
}

fn kind(msg: &Msg) -> String {
    match msg {
        Msg::Json(v) => {
            let (key, inner) = v.as_object().unwrap().iter().next().unwrap();
            match inner.as_object().and_then(|o| o.keys().next()) {
                Some(sub) if key == "serverContent" => sub.clone(),
                _ => key.clone(),
            }
        }
        Msg::Close(code) => format!("close {code:?}"),
        Msg::Gone => "gone".to_owned(),
    }
}

fn kinds(msgs: &[Msg]) -> Vec<String> {
    msgs.iter().map(kind).collect()
}

const QUIET: Duration = Duration::from_millis(300);

#[test]
fn translates_loud_frames_with_the_language_pitch() {
    let fake = Fake::start(Script::default().key("paid", KEY).bands(&[300.0, 600.0]));
    let mut c = connect(&fake, KEY).unwrap();
    c.setup("ru");
    assert_eq!(kinds(&c.drain(QUIET)), ["setupComplete"]);
    for _ in 0..3 {
        c.audio(&quiet());
    }
    assert!(c.drain(QUIET).is_empty(), "quiet frames get no answer");
    for _ in 0..5 {
        c.audio(&loud());
    }
    c.audio(&quiet());
    c.end();
    let msgs = c.drain(QUIET);
    assert_eq!(
        kinds(&msgs),
        [
            "inputTranscription",
            "modelTurn",
            "modelTurn",
            "modelTurn",
            "modelTurn",
            "modelTurn",
            "outputTranscription",
            "turnComplete",
            "usageMetadata"
        ]
    );
    let audio: Vec<i16> = msgs.iter().filter_map(audio_of).flatten().collect();
    assert_eq!(audio.len(), 5 * 2400);
    analysis::check_bands(&audio[1200..10800], OUTPUT_RATE, &[440.0], &[880.0, 660.0]).unwrap();

    let s = &fake.sessions()[0];
    assert_eq!(
        (s.n, s.target.as_str(), s.key.as_deref()),
        (1, "ru", Some("paid"))
    );
    assert_eq!(s.model, "models/gemini-4-live-translate");
    assert_eq!(
        (s.frames.len(), s.loud_frames().count(), s.stream_ends.len()),
        (9, 5, 1)
    );
    assert!(s.acked().is_some());
    assert_eq!(s.turns_completed().len(), 1);
    let f = &s.frames[3];
    assert!(f.levels[0] > 0.2 && f.levels[1] < 0.005, "{:?}", f.levels);
    assert!((s.sent_secs() - 0.5).abs() < 1e-9 && (s.received_secs() - 0.9).abs() < 1e-9);
    assert!(
        !format!("{:?}", fake.records()).contains(KEY),
        "records never keep values"
    );
}

#[test]
fn errors_instead_of_the_setup_ack() {
    let fake = Fake::start(Script::default().session(|s| match s.n {
        1 => Behavior::RejectKey,
        2 => Behavior::DenyPermission,
        3 => Behavior::Quota,
        _ => Behavior::BadConfig,
    }));
    for (code, status) in [
        (401, "UNAUTHENTICATED"),
        (403, "PERMISSION_DENIED"),
        (429, "RESOURCE_EXHAUSTED"),
    ] {
        let mut c = connect(&fake, KEY).unwrap();
        c.setup("en");
        let Some(Msg::Json(v)) = c.recv(QUIET) else {
            panic!("no error frame")
        };
        assert_eq!(
            (v["error"]["code"].as_u64(), v["error"]["status"].as_str()),
            (Some(code), Some(status))
        );
        assert!(c.recv(QUIET).is_none(), "the client closes, not the fake");
    }
    let mut c = connect(&fake, KEY).unwrap();
    c.setup("en");
    assert!(matches!(c.recv(QUIET), Some(Msg::Close(Some(1007)))));
    assert_eq!(
        fake.sessions()[3].ended.as_ref().unwrap().1,
        End::ServerClosed(1007)
    );
    assert!(fake.sessions().iter().all(|s| s.acked().is_none()));
    let codes: Vec<Vec<u16>> = fake
        .sessions()
        .iter()
        .map(|s| s.errors().iter().map(|e| e.1).collect())
        .collect();
    assert_eq!(codes, [vec![401], vec![403], vec![429], vec![]]);
}

#[test]
fn rejects_only_the_key_of_direction_b() {
    let fake = Fake::start(Script::default().session(|s| {
        if s.target == "ru" {
            Behavior::RejectKey
        } else {
            Behavior::Normal
        }
    }));
    let mut en = connect(&fake, KEY).unwrap();
    en.setup("en");
    let mut ru = connect(&fake, KEY).unwrap();
    ru.setup("ru");
    assert_eq!(kinds(&en.drain(QUIET)), ["setupComplete"]);
    assert_eq!(kinds(&ru.drain(QUIET)), ["error"]);
    en.audio(&loud());
    assert_eq!(kinds(&en.drain(QUIET)), ["inputTranscription", "modelTurn"]);
}

#[test]
fn withheld_ack_records_the_setup() {
    let fake = Fake::start(Script::default().session(|_| Behavior::NoSetupAck));
    let mut c = connect(&fake, KEY).unwrap();
    c.setup("de");
    assert!(c.recv(Duration::from_secs(1)).is_none());
    let s = &fake.sessions()[0];
    assert_eq!((s.target.as_str(), s.acked()), ("de", None));
    c.close();
    fake.wait("client close", QUIET, |r| r.sessions[0].ended.clone());
    assert_eq!(
        fake.sessions()[0].ended.as_ref().unwrap().1,
        End::ClientClosed(None)
    );
}

#[test]
fn drops_cleanly_or_abnormally() {
    let fake = Fake::start(Script::default().session(|s| match s.n {
        1 => Behavior::Drop {
            after: After::Setup,
            abnormal: false,
        },
        _ => Behavior::Drop {
            after: After::Frames(2),
            abnormal: true,
        },
    }));
    let mut c = connect(&fake, KEY).unwrap();
    c.setup("en");
    assert_eq!(
        kinds(&c.drain(QUIET)),
        ["setupComplete", "close Some(1000)"]
    );
    let mut c = connect(&fake, KEY).unwrap();
    c.setup("en");
    c.audio(&loud());
    assert_eq!(
        kinds(&c.drain(QUIET)),
        ["setupComplete", "inputTranscription", "modelTurn"]
    );
    c.audio(&loud());
    assert_eq!(
        kinds(&c.drain(QUIET)),
        ["gone"],
        "TCP closed without a close frame"
    );
    assert_eq!(
        fake.sessions()[1].ended.as_ref().unwrap().1,
        End::ServerDropped
    );
}

#[test]
fn drops_a_pause_after_the_last_loud_frame() {
    let pause = Duration::from_millis(1200);
    let step = Duration::from_millis;
    let fake = Fake::start(Script::default().session(move |_| Behavior::Drop {
        after: After::Pause(pause),
        abnormal: true,
    }));
    let mut c = connect(&fake, KEY).unwrap();
    c.setup("en");
    c.audio(&loud());
    fake.wait("first frame", pause, |r| {
        r.sessions
            .first()
            .filter(|s| !s.frames.is_empty())
            .map(|_| ())
    });
    std::thread::sleep(step(500));
    c.audio(&loud());
    fake.wait("second frame", pause, |r| {
        (r.sessions[0].frames.len() >= 2).then_some(())
    });
    std::thread::sleep(step(500));
    c.audio(&quiet());
    fake.wait("quiet frame", pause, |r| {
        (r.sessions[0].frames.len() >= 3).then_some(())
    });
    let msgs = c.drain(Duration::from_secs(3));
    assert_eq!(
        kinds(&msgs).last().map(String::as_str),
        Some("gone"),
        "{msgs:?}"
    );
    let session = &fake.sessions()[0];
    let (t, end) = session.ended.clone().unwrap();
    assert_eq!(end, End::ServerDropped);
    let last_loud = session
        .frames
        .iter()
        .rfind(|f| f.rms >= analysis::LOUD_RMS)
        .unwrap()
        .t;
    assert_eq!(session.frames.len(), 3, "two loud frames and a quiet one");
    // Both gaps must exceed the drop tolerance, as measured at the fake, so neither
    // the first loud frame nor the quiet frame can pass as the timer's origin.
    let first_gap = last_loud.saturating_sub(session.frames[0].t);
    let quiet_at = session.frames[2].t;
    let quiet_gap = quiet_at.saturating_sub(last_loud);
    assert!(
        first_gap > step(250),
        "loud frames too close: {first_gap:?}"
    );
    assert!(
        quiet_gap > step(250),
        "quiet frame too close: {quiet_gap:?}"
    );
    assert!(quiet_at < t, "the drop came before the quiet frame");
    let after = t.saturating_sub(last_loud);
    assert!(
        after >= pause && after < pause + step(250),
        "dropped {after:?} after the last loud frame"
    );
}

#[test]
fn go_away_with_tail_and_close_after_the_next_answer() {
    let fake = Fake::start(
        Script::default()
            .pitch(Pitch::Session)
            .session(|s| match s.n {
                1 => Behavior::GoAway {
                    after_frames: 3,
                    time_left: 3.0,
                    tail_secs: 0.5,
                    marker: 1000.0,
                    end: GoAwayEnd::AfterNextAnswer,
                },
                _ => Behavior::Normal,
            }),
    );
    let mut old = connect(&fake, KEY).unwrap();
    old.setup("en");
    for _ in 0..3 {
        old.audio(&loud());
    }
    let msgs = old.drain(QUIET);
    let goaway = msgs.iter().position(|m| kind(m) == "goAway").unwrap();
    let Msg::Json(v) = &msgs[goaway] else {
        unreachable!()
    };
    assert_eq!(v["goAway"]["timeLeft"], "3s");
    let before: Vec<i16> = msgs[..goaway]
        .iter()
        .filter_map(audio_of)
        .flatten()
        .collect();
    let tail: Vec<i16> = msgs[goaway..]
        .iter()
        .filter_map(audio_of)
        .flatten()
        .collect();
    assert_eq!(
        (before.len(), tail.len()),
        (2 * 2400, 12_000),
        "frame 3 is not answered"
    );
    analysis::check_bands(&before[600..4200], OUTPUT_RATE, &[session_hz(1)], &[1000.0]).unwrap();
    analysis::check_bands(&tail[600..11_400], OUTPUT_RATE, &[1000.0], &[session_hz(1)]).unwrap();

    let mut new = connect(&fake, KEY).unwrap();
    new.setup("en");
    new.audio(&loud());
    let answer: Vec<i16> = new
        .drain(QUIET)
        .iter()
        .filter_map(audio_of)
        .flatten()
        .collect();
    analysis::check_bands(&answer[600..1800], OUTPUT_RATE, &[session_hz(2)], &[1000.0]).unwrap();
    assert_eq!(kinds(&old.drain(QUIET)), ["close Some(1000)"]);
    let r = fake.records();
    let closed = r.sessions[0].ended.as_ref().unwrap().0;
    assert!(
        closed >= r.sessions[1].answers[0].t,
        "closed after the new session's first chunk"
    );
    let go_away_sent = r.sessions[0].go_away().unwrap();
    assert!(
        r.sessions[0].answers[2].t >= go_away_sent,
        "the tail follows GoAway"
    );
}

#[test]
fn go_away_that_stays_open_keeps_sending_until_the_client_closes() {
    let fake = Fake::start(Script::default().session(|_| Behavior::GoAway {
        after_frames: 1,
        time_left: 10.0,
        tail_secs: 0.2,
        marker: 1000.0,
        end: GoAwayEnd::Stay,
    }));
    let mut c = connect(&fake, KEY).unwrap();
    c.setup("en");
    c.audio(&loud());
    let started = Instant::now();
    let mut chunks = 0;
    while started.elapsed() < Duration::from_millis(600) {
        if let Some(msg) = c.recv(QUIET) {
            chunks += usize::from(audio_of(&msg).is_some());
        }
    }
    assert!(
        (6..=10).contains(&chunks),
        "tail 2 chunks plus about one per 100 ms: {chunks}"
    );
    c.close();
    let ended = fake.wait("client close", QUIET, |r| r.sessions[0].ended.clone());
    assert_eq!(ended.1, End::ClientClosed(None));
}

#[test]
fn delay_postpones_every_answer() {
    let fake =
        Fake::start(Script::default().session(|_| Behavior::Delay(Duration::from_millis(400))));
    let mut c = connect(&fake, KEY).unwrap();
    c.setup("en");
    let sent = Instant::now();
    assert_eq!(kinds(&c.drain(Duration::from_secs(1))), ["setupComplete"]);
    let acked = fake.sessions()[0].acked().unwrap();
    assert!(acked.saturating_sub(fake.sessions()[0].opened) >= Duration::from_millis(400));
    c.audio(&loud());
    let sent_audio = Instant::now();
    assert!(c.recv(Duration::from_millis(300)).is_none());
    assert_eq!(kind(&c.recv(QUIET).unwrap()), "inputTranscription");
    assert!(
        sent_audio.elapsed() >= Duration::from_millis(400)
            && sent.elapsed() < Duration::from_secs(3)
    );
}

#[test]
fn burst_answers_once_at_the_stream_end() {
    let fake = Fake::start(Script::default().session(|_| Behavior::Burst {
        secs: 0.9,
        marker: Some(1200.0),
    }));
    let mut c = connect(&fake, KEY).unwrap();
    c.setup("ru");
    c.drain(QUIET);
    for _ in 0..4 {
        c.audio(&loud());
    }
    assert_eq!(kinds(&c.drain(QUIET)), ["inputTranscription"]);
    c.end();
    let msgs = c.drain(QUIET);
    let audio: Vec<i16> = msgs.iter().filter_map(audio_of).flatten().collect();
    assert_eq!(audio.len(), 21_600);
    analysis::check_bands(&audio[1200..20_400], OUTPUT_RATE, &[1200.0], &[440.0]).unwrap();
    assert_eq!(
        &kinds(&msgs)[9..],
        ["outputTranscription", "turnComplete", "usageMetadata"]
    );
}

#[test]
fn echo_key_sends_a_transcript_then_an_error_with_the_value() {
    let fake = Fake::start(Script::default().session(|_| Behavior::EchoKey));
    let mut c = connect(&fake, KEY).unwrap();
    c.setup("en");
    c.drain(QUIET);
    c.audio(&loud());
    let msgs = c.drain(QUIET);
    assert_eq!(
        kinds(&msgs),
        ["inputTranscription", "outputTranscription", "error"]
    );
    let text = |m: &Msg| match m {
        Msg::Json(v) => v.to_string(),
        _ => String::new(),
    };
    assert!(text(&msgs[1]).contains(KEY) && text(&msgs[2]).contains(KEY));
}

#[test]
fn upgrades_fail_by_attempt_and_key() {
    let fake = Fake::start(
        Script::default()
            .key("paid", KEY)
            .upgrade(|u| (u.attempt <= 3 && u.key.as_deref() == Some("paid")).then_some(503)),
    );
    let refused = |fake: &Fake| match connect(fake, KEY) {
        Err(tungstenite::Error::Http(response)) => assert_eq!(response.status(), 503),
        other => panic!("expected HTTP 503, got {:?}", other.err()),
    };
    refused(&fake);
    // Within the failing attempts, a key the script does not know is let through.
    connect(&fake, "something-else").unwrap().setup("en");
    fake.wait("session 1", QUIET, |r| r.sessions.first().map(|_| ()));
    refused(&fake);
    connect(&fake, KEY).unwrap().setup("en");
    fake.wait("session 2", QUIET, |r| r.sessions.get(1).map(|_| ()));
    let r = fake.records();
    let connections: Vec<_> = r
        .connections
        .iter()
        .map(|c| (c.attempt, c.key.as_deref(), c.failed))
        .collect();
    assert_eq!(
        connections,
        [
            (1, Some("paid"), Some(503)),
            (2, None, None),
            (3, Some("paid"), Some(503)),
            (4, Some("paid"), None)
        ]
    );
    let keys: Vec<_> = r.sessions.iter().map(|s| s.key.as_deref()).collect();
    assert_eq!(keys, [None, Some("paid")]);
}

#[test]
fn dead_port_refuses_connections() {
    let dead = DeadPort::new();
    let error = std::net::TcpStream::connect(("127.0.0.1", dead.port)).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::ConnectionRefused);
}

/// A session whose setup was not acknowledged (withheld, or answered with
/// an error) records input that arrives anyway but never translates it.
#[test]
fn unacknowledged_sessions_record_input_but_never_answer() {
    for behavior in [
        Behavior::NoSetupAck,
        Behavior::RejectKey,
        Behavior::DenyPermission,
        Behavior::Quota,
    ] {
        let chosen = behavior.clone();
        let fake = Fake::start(Script::default().session(move |_| chosen.clone()));
        let mut c = connect(&fake, KEY).unwrap();
        c.setup("ru");
        let before = kinds(&c.drain(QUIET));
        assert!(
            !before.contains(&"setupComplete".to_owned()),
            "{behavior:?}: {before:?}"
        );
        c.audio(&loud());
        c.end();
        let after = kinds(&c.drain(QUIET));
        assert!(
            after.is_empty() || after.iter().all(|k| k.starts_with("close")),
            "{behavior:?}: answered input before a setup ack: {after:?}"
        );
        let s = &fake.sessions()[0];
        assert_eq!(
            s.frames.len(),
            1,
            "{behavior:?}: the early frame is recorded"
        );
        assert!(s.answers.is_empty(), "{behavior:?}: {:?}", s.answers);
    }
}

/// Attempt numbers and the connection log follow the order in which TCP
/// connections were accepted, not the order in which their handshakes finished.
#[test]
fn attempts_follow_the_tcp_order_not_the_handshake_order() {
    let (a, b) = ("e2e-dummy-attempt-a", "e2e-dummy-attempt-b");
    let fake = Fake::start(Script::default().key("a", a).key("b", b));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let request = |key: &str| {
        let mut request = fake.endpoint().into_client_request().unwrap();
        request
            .headers_mut()
            .insert("x-goog-api-key", key.parse().unwrap());
        request
    };
    let (first, second) = rt.block_on(async {
        let first = TcpStream::connect(fake.addr).await.unwrap();
        let second = TcpStream::connect(fake.addr).await.unwrap();
        (first, second)
    });
    // The second TCP connection finishes its handshake first.
    let _second = rt
        .block_on(tokio_tungstenite::client_async(request(b), second))
        .unwrap();
    let _first = rt
        .block_on(tokio_tungstenite::client_async(request(a), first))
        .unwrap();
    let log: Vec<(u32, Option<String>)> = fake
        .records()
        .connections
        .iter()
        .map(|c| (c.attempt, c.key.clone()))
        .collect();
    assert_eq!(
        log,
        [(1, Some("a".to_owned())), (2, Some("b".to_owned()))],
        "attempt 1 is the first TCP connection, logged first"
    );
}

/// A TCP connection closed without any HTTP request is a connection attempt too, so "no
/// connection" checks cannot pass while a client really opened TCP; it is not upgraded.
#[test]
fn a_tcp_connection_without_an_upgrade_is_recorded() {
    let fake = Fake::start(Script::default());
    let _client = connect(&fake, KEY).expect("upgrade");
    drop(std::net::TcpStream::connect(fake.addr).unwrap());
    let records = fake.wait("both connections", Duration::from_secs(2), |r| {
        (r.connections.len() == 2).then(|| r.clone())
    });
    let upgraded: Vec<bool> = records.connections.iter().map(|c| c.upgraded).collect();
    assert_eq!(upgraded, [true, false]);
}
