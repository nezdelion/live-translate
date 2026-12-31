//! Provider tests against fake servers on loopback.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use lt_core::Credential;
use lt_core::config::{Config, Provider};
use lt_core::provider::{
    Connected, ProviderError, ProviderErrorKind as Kind, ProviderKind, SessionConfig, SessionEvent,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::Frame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::{CloseCode, Data, OpCode};
use tokio_tungstenite::tungstenite::{Message, handshake::server};

use crate::{Connector, GeminiLiveKind};

const KEY: &str = "AIzaTestKey-0123456789";

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
type ServerWs = WebSocketStream<Box<dyn Io>>;

/// A test CA and a `localhost` server config signed by it.
struct TestTls {
    ca: CertificateDer<'static>,
    server: Arc<rustls::ServerConfig>,
}

// rustls 0.23.48 deprecates the ring provider (no post-quantum key exchange); the design
// keeps ring to avoid the aws-lc-rs build toolchain.
#[allow(deprecated)]
fn install_crypto() {
    // Another test may have installed it already.
    let _ = rustls::crypto::ring::default_provider().install_default();
}

fn test_tls() -> TestTls {
    install_crypto();
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    // With the default name of the server's certificate too, Windows takes that for self-signed.
    ca_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Test CA");
    let ca = rcgen::CertifiedIssuer::self_signed(ca_params, ca_key).unwrap();
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["localhost".to_owned()])
        .unwrap()
        .signed_by(&key, &ca)
        .unwrap();
    let server = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
        )
        .unwrap();
    TestTls {
        ca: ca.der().clone(),
        server: Arc::new(server),
    }
}

/// Listens on loopback; returns the `localhost` base URL for `scheme` and the listener.
async fn listen(scheme: &str) -> (String, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (format!("{scheme}://localhost:{port}"), listener)
}

async fn accept(
    listener: &TcpListener,
    tls: Option<&Arc<rustls::ServerConfig>>,
) -> Option<Box<dyn Io>> {
    let (tcp, _) = listener.accept().await.unwrap();
    match tls {
        // A client that rejects the certificate aborts the handshake.
        Some(config) => tokio_rustls::TlsAcceptor::from(config.clone())
            .accept(tcp)
            .await
            .ok()
            .map(|s| Box::new(s) as Box<dyn Io>),
        None => Some(Box::new(tcp)),
    }
}

/// Serves one WebSocket connection with `script`, which also gets the key header.
async fn serve_ws<F, Fut>(
    tls: Option<Arc<rustls::ServerConfig>>,
    script: F,
) -> (String, JoinHandle<()>)
where
    F: FnOnce(ServerWs, String) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send,
{
    let (url, listener) = listen(if tls.is_some() { "wss" } else { "ws" }).await;
    let server = tokio::spawn(async move {
        let Some(stream) = accept(&listener, tls.as_ref()).await else {
            return;
        };
        let mut key = String::new();
        let ws =
            tokio_tungstenite::accept_hdr_async(stream, |request: &server::Request, response| {
                key = request
                    .headers()
                    .get("x-goog-api-key")
                    .map_or_default(|v| v.to_str().unwrap().to_owned());
                Ok(response)
            })
            .await
            .unwrap();
        script(ws, key).await;
    });
    (url, server)
}

async fn recv_json(ws: &mut ServerWs) -> Value {
    loop {
        match ws.next().await.unwrap().unwrap() {
            Message::Text(text) => return serde_json::from_str(&text).unwrap(),
            Message::Binary(bytes) => return serde_json::from_slice(&bytes).unwrap(),
            _ => {}
        }
    }
}

async fn send_json(ws: &mut ServerWs, value: Value) {
    ws.send(Message::text(value.to_string())).await.unwrap();
}

/// Accepts the setup and acknowledges it.
async fn accept_setup(ws: &mut ServerWs) -> Value {
    let setup = recv_json(ws).await;
    send_json(ws, json!({"setupComplete": {}})).await;
    setup
}

/// Serves plain HTTP/1.1 (optionally over TLS), one response per connection in order.
/// Returns the base URL and the received request heads.
async fn serve_http(
    tls: Option<Arc<rustls::ServerConfig>>,
    responses: Vec<String>,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let (url, listener) = listen(if tls.is_some() { "https" } else { "http" }).await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let log = requests.clone();
    tokio::spawn(async move {
        for response in responses {
            let Some(mut stream) = accept(&listener, tls.as_ref()).await else {
                continue;
            };
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                if stream.read(&mut byte).await.unwrap_or(0) == 0 {
                    break;
                }
                head.push(byte[0]);
            }
            log.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&head).into_owned());
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.shutdown().await.ok();
        }
    });
    (url, requests)
}

fn http_response(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
        body.len()
    )
}

fn provider(endpoint: Option<&str>, rest: Option<&str>) -> Provider {
    Provider {
        session_endpoint: endpoint.map(Into::into),
        rest_endpoint: rest.map(Into::into),
        ..Config::default().providers["gemini"].clone()
    }
}

fn kind(extra_roots: &[CertificateDer<'static>]) -> GeminiLiveKind {
    install_crypto();
    GeminiLiveKind::new(Connector::with_roots(extra_roots).unwrap())
}

fn config(voice: Option<&str>) -> SessionConfig {
    SessionConfig {
        target: "ru".into(),
        source_language: None,
        echo: false,
        voice: voice.map(Into::into),
    }
}

async fn connect(url: &str) -> Result<Connected, ProviderError> {
    kind(&[])
        .connect(
            &provider(Some(url), None),
            &config(None),
            &Credential::new(KEY),
        )
        .await
}

async fn next_events(connected: &mut Connected) -> Vec<Result<SessionEvent, ProviderError>> {
    let mut events = Vec::new();
    while let Some(event) = connected.events.next().await {
        events.push(event);
    }
    events
}

// ---------------------------------------------------------------- kind

#[test]
fn endpoint_defaults_and_overrides() {
    let gemini = kind(&[]);
    let cases = [
        (
            None,
            None,
            crate::DEFAULT_ENDPOINT,
            Some(crate::DEFAULT_REST),
        ),
        (
            Some("wss://proxy.example/ws"),
            Some("https://proxy.example"),
            "wss://proxy.example/ws",
            Some("https://proxy.example"),
        ),
        (
            Some("wss://proxy.example/ws"),
            None,
            "wss://proxy.example/ws",
            None,
        ),
        (
            None,
            Some("https://rest.example"),
            crate::DEFAULT_ENDPOINT,
            Some("https://rest.example"),
        ),
    ];
    for (endpoint, rest, session, expected_rest) in cases {
        let endpoints = gemini.endpoints(&provider(endpoint, rest));
        assert_eq!(
            (endpoints.session.as_str(), endpoints.rest.as_deref()),
            (session, expected_rest)
        );
    }
}

#[test]
fn model_normalization() {
    let gemini = kind(&[]);
    for (model, expected) in [
        (None, "models/gemini-4-live-translate"),
        (
            Some("gemini-5-live-translate"),
            "models/gemini-5-live-translate",
        ),
        (
            Some("models/gemini-5-live-translate"),
            "models/gemini-5-live-translate",
        ),
        (
            Some("models/models/gemini-5-live-translate"),
            "models/gemini-5-live-translate",
        ),
    ] {
        let p = Provider {
            model: model.map(Into::into),
            ..provider(None, None)
        };
        assert_eq!(crate::model(&p), expected);
        assert_eq!(gemini.validate_instance(&p), [] as [std::string::String; 0]);
    }
    for bad in ["models/", "gemini 5", ""] {
        let p = Provider {
            model: Some(bad.into()),
            ..provider(None, None)
        };
        assert_eq!(
            gemini.validate_instance(&p),
            [format!("model `{bad}` is not a valid model id")]
        );
    }
}

#[test]
fn gemini_capabilities() {
    let caps = kind(&[]).capabilities();
    assert!(
        caps.speech_output
            && caps.voice_selection
            && caps.voice_replication
            && caps.echo
            && caps.source_auto_detect
    );
    assert!(!caps.source_selection);
    assert!(
        ["ru", "en", "pt-BR", "zh-Hant", "nb"]
            .iter()
            .all(|c| caps.target_languages.supports(c))
    );
    assert!(!caps.target_languages.supports("xx"));
}

#[tokio::test]
async fn voices_unsupported_without_rest_endpoint() {
    let p = provider(Some("wss://proxy.example/ws"), None);
    let error = kind(&[])
        .voices(&p, "ru", &Credential::new(KEY))
        .await
        .unwrap_err();
    assert_eq!(error.kind, Kind::Unsupported);
}

// ---------------------------------------------------------------- session

#[tokio::test]
async fn plain_session_round_trip() {
    let (url, server) = serve_ws(None, |mut ws, key| async move {
        assert_eq!(key, KEY);
        let setup = accept_setup(&mut ws).await;
        assert_eq!(setup["setup"]["model"], "models/gemini-4-live-translate");
        assert_eq!(setup["setup"]["generationConfig"]["translationConfig"]["targetLanguageCode"], "ru");
        assert_eq!(recv_json(&mut ws).await, json!({"realtimeInput": {"audio": {"data": "AQACAA==", "mimeType": "audio/pcm;rate=16000"}}}));
        assert_eq!(recv_json(&mut ws).await, json!({"realtimeInput": {"audioStreamEnd": true}}));
        let mixed = json!({"serverContent": {
            "inputTranscription": {"text": "hallo"}, "outputTranscription": {"text": "privet"},
            "modelTurn": {"parts": [{"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": "AwAEAA=="}}]},
            "turnComplete": true}, "usageMetadata": {"totalTokenCount": 3}});
        ws.send(Message::binary(mixed.to_string().into_bytes())).await.unwrap();
        send_json(&mut ws, json!({"serverContent": {"interrupted": true,
            "modelTurn": {"parts": [{"inlineData": {"mimeType": "audio/pcm", "data": "AQAC"}}, {"inlineData": {"mimeType": "audio/pcm", "data": "BQA="}}]}}})).await;
        ws.close(None).await.unwrap();
    })
    .await;

    let mut connected = connect(&url).await.unwrap();
    connected.session.send_audio(&[1, 2]).await.unwrap();
    connected.session.end_stream().await.unwrap();
    let events = next_events(&mut connected).await;
    assert_eq!(
        events,
        [
            Ok(SessionEvent::Heard("hallo".into())),
            Ok(SessionEvent::Said("privet".into())),
            Ok(SessionEvent::Audio(vec![3, 4])),
            Ok(SessionEvent::TurnComplete),
            Ok(SessionEvent::Warning(
                "audio part with odd length dropped".into()
            )),
            Ok(SessionEvent::Audio(vec![5])),
            Ok(SessionEvent::Interrupted),
        ]
    );
    server.await.unwrap();
}

#[tokio::test]
async fn tls_with_trusted_and_untrusted_certificate() {
    let tls = test_tls();
    for trusted in [true, false] {
        let (url, server) = serve_ws(Some(tls.server.clone()), |mut ws, _| async move {
            accept_setup(&mut ws).await;
        })
        .await;
        let roots = if trusted {
            vec![tls.ca.clone()]
        } else {
            Vec::new()
        };
        let result = kind(&roots)
            .connect(
                &provider(Some(&url), None),
                &config(None),
                &Credential::new(KEY),
            )
            .await;
        match result {
            Ok(_) => assert!(trusted),
            Err(e) => assert!(!trusted && e.kind == Kind::Network, "{e:?}"),
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn setup_never_acknowledged_times_out() {
    let (seen, setup_seen) = oneshot::channel();
    let (url, _server) = serve_ws(None, |mut ws, _| async move {
        recv_json(&mut ws).await;
        seen.send(()).unwrap();
        std::future::pending::<()>().await;
    })
    .await;
    let attempt = tokio::spawn(async move { connect(&url).await.map(|_| ()) });
    setup_seen.await.unwrap();
    // Only the timeout is left to happen; let the paused clock run to it.
    tokio::time::pause();
    let error = attempt.await.unwrap().unwrap_err();
    assert_eq!(
        (error.kind, error.message.as_str()),
        (
            Kind::Network,
            "session setup was not acknowledged within 10 s"
        )
    );
}

#[tokio::test]
async fn oversize_fragmented_message_is_retryable() {
    let (url, _server) = serve_ws(None, |mut ws, _| async move {
        accept_setup(&mut ws).await;
        let fragment = vec![b' '; 8 << 20];
        ws.send(Message::Frame(Frame::message(
            fragment.clone(),
            OpCode::Data(Data::Text),
            false,
        )))
        .await
        .unwrap();
        for _ in 0..4 {
            ws.send(Message::Frame(Frame::message(
                fragment.clone(),
                OpCode::Data(Data::Continue),
                false,
            )))
            .await
            .unwrap();
        }
        std::future::pending::<()>().await;
    })
    .await;
    let mut connected = connect(&url).await.unwrap();
    let error = connected.events.next().await.unwrap().unwrap_err();
    assert!(
        error.kind == Kind::Network && !error.kind.is_fatal(),
        "{error:?}"
    );
}

#[tokio::test]
async fn error_frame_is_fatal_during_setup_and_session() {
    let frame = json!({"error": {"code": 400, "message": format!("API key not valid: {KEY}"), "status": "INVALID_ARGUMENT"}});
    for during_setup in [true, false] {
        let frame = frame.clone();
        let (url, _server) = serve_ws(None, move |mut ws, _| async move {
            if during_setup {
                recv_json(&mut ws).await;
            } else {
                accept_setup(&mut ws).await;
            }
            send_json(&mut ws, frame).await;
            std::future::pending::<()>().await;
        })
        .await;
        let error = match connect(&url).await {
            Ok(mut connected) => connected.events.next().await.unwrap().unwrap_err(),
            Err(error) => error,
        };
        assert_eq!(error.kind, Kind::InvalidKey, "during setup: {during_setup}");
        assert!(
            error.kind.is_fatal() && !error.message.contains(KEY),
            "{}",
            error.message
        );
    }
}

#[tokio::test]
async fn close_codes_during_session() {
    let cases = [
        (
            1007,
            "API key not valid. Please pass a valid API key.",
            Some(Kind::InvalidKey),
        ),
        (1000, "", None),
    ];
    for (code, reason, expected) in cases {
        let (url, server) = serve_ws(None, move |mut ws, _| async move {
            accept_setup(&mut ws).await;
            ws.close(Some(CloseFrame {
                code: CloseCode::from(code),
                reason: reason.into(),
            }))
            .await
            .unwrap();
        })
        .await;
        let mut connected = connect(&url).await.unwrap();
        let events = next_events(&mut connected).await;
        let kinds: Vec<_> = events
            .iter()
            .map(|e| e.as_ref().unwrap_err().kind)
            .collect();
        assert_eq!(kinds, expected.into_iter().collect::<Vec<_>>(), "{code}");
        server.await.unwrap();
    }
}

#[tokio::test]
async fn upgrade_rejection_is_classified() {
    let (base, _) = serve_http(None, vec![http_response("403 Forbidden", "", "")]).await;
    let url = base.replace("http://", "ws://");
    assert_eq!(
        connect(&url).await.err().unwrap().kind,
        Kind::PermissionDenied
    );
}

#[tokio::test]
async fn go_away_drains_until_the_cut_then_drops_late_audio() {
    let (late, send_late) = oneshot::channel::<()>();
    let (url, server) = serve_ws(None, |mut ws, _| async move {
        accept_setup(&mut ws).await;
        let audio = json!({"serverContent": {"modelTurn": {"parts": [{"inlineData": {"mimeType": "audio/pcm", "data": "AQA="}}]}}});
        send_json(&mut ws, json!({"goAway": {"timeLeft": "0.2s"}})).await;
        send_json(&mut ws, audio.clone()).await;
        send_late.await.unwrap();
        send_json(&mut ws, audio).await;
    })
    .await;
    let mut connected = connect(&url).await.unwrap();
    assert_eq!(
        connected.events.next().await.unwrap(),
        Ok(SessionEvent::GoAway)
    );
    let go_away = Instant::now();
    assert_eq!(
        connected.events.next().await.unwrap(),
        Ok(SessionEvent::Audio(vec![1]))
    );
    assert_eq!(connected.events.next().await, None);
    // The advertised 0.2 s, not the 5 s limit, ends the drain.
    let drained = go_away.elapsed();
    assert!(
        drained >= Duration::from_millis(150) && drained < Duration::from_secs(2),
        "{drained:?}"
    );
    late.send(()).unwrap();
    server.await.unwrap();
    assert_eq!(connected.events.next().await, None);
}

// ---------------------------------------------------------------- verify and voices

#[tokio::test]
async fn verify_uses_live_setup_without_audio() {
    let (url, server) = serve_ws(None, |mut ws, key| async move {
        assert_eq!(key, KEY);
        let setup = accept_setup(&mut ws).await;
        assert_eq!(
            setup["setup"]["generationConfig"]["translationConfig"]["targetLanguageCode"],
            "en"
        );
        assert!(
            setup["setup"]["generationConfig"]
                .get("speechConfig")
                .is_none()
        );
        // Nothing but the close follows.
        assert!(matches!(
            ws.next().await,
            Some(Ok(Message::Close(_))) | None
        ));
    })
    .await;
    kind(&[])
        .verify(&provider(Some(&url), None), &Credential::new(KEY))
        .await
        .unwrap();
    server.await.unwrap();
}

fn voices_page(voices: &[(&str, &str)], next: &str) -> String {
    let voices: Vec<Value> = voices.iter().map(|(name, lang)| json!({"type": "prebuilt", "id": name.to_lowercase(), "display_name": name, "language_code": lang})).collect();
    let body = json!({"voices": voices, "next_page_token": next}).to_string();
    http_response("200 OK", "Content-Type: application/json\r\n", &body)
}

#[tokio::test]
async fn voices_follow_pages_and_match_primary_subtag() {
    let pages = vec![
        voices_page(&[("Kore", "ru-RU"), ("Puck", "en-US")], "p2"),
        voices_page(&[("Ivan", "ru")], ""),
    ];
    let (base, requests) = serve_http(None, pages).await;
    let p = provider(None, Some(&base));
    let voices = kind(&[])
        .voices(&p, "ru", &Credential::new(KEY))
        .await
        .unwrap();
    let names: Vec<_> = voices.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, ["Kore", "Ivan"]);
    let requests = requests.lock().unwrap();
    assert!(
        requests[0].starts_with("GET /v1beta/voices?type=prebuilt HTTP/1.1"),
        "{}",
        requests[0]
    );
    assert!(
        requests[1].starts_with("GET /v1beta/voices?type=prebuilt&page_token=p2 HTTP/1.1"),
        "{}",
        requests[1]
    );
    assert!(
        requests
            .iter()
            .all(|r| r.contains(&format!("x-goog-api-key: {KEY}")))
    );
}

#[tokio::test]
async fn voices_over_https_need_a_trusted_certificate() {
    let tls = test_tls();
    for trusted in [true, false] {
        let (base, _) = serve_http(
            Some(tls.server.clone()),
            vec![voices_page(&[("Kore", "ru-RU")], "")],
        )
        .await;
        let roots = if trusted {
            vec![tls.ca.clone()]
        } else {
            Vec::new()
        };
        let result = kind(&roots)
            .voices(&provider(None, Some(&base)), "ru", &Credential::new(KEY))
            .await;
        match result {
            Ok(voices) => assert!(trusted && voices.len() == 1),
            Err(e) => assert!(!trusted && e.kind == Kind::Network, "{e:?}"),
        }
    }
}

#[tokio::test]
async fn redirect_is_not_followed_with_the_key() {
    let (target, target_requests) = serve_http(None, vec![voices_page(&[], "")]).await;
    let redirect = http_response(
        "302 Found",
        &format!("Location: {target}/v1beta/voices\r\n"),
        "",
    );
    let (base, _) = serve_http(None, vec![redirect]).await;
    let error = kind(&[])
        .voices(&provider(None, Some(&base)), "ru", &Credential::new(KEY))
        .await
        .unwrap_err();
    assert_eq!(error.kind, Kind::Network);
    assert!(target_requests.lock().unwrap().is_empty());
}

// Capture whether a credential reached tracing without retaining or printing the text.
#[derive(Clone, Default)]
struct KeyTrace(Arc<Mutex<Vec<(&'static str, tracing::Level)>>>);

impl tracing::Subscriber for KeyTrace {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        tracing::span::Id::from_u64(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        struct ContainsKey(bool);
        impl tracing::field::Visit for ContainsKey {
            fn record_debug(&mut self, _: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0 |= format!("{value:?}").contains(KEY);
            }
        }
        let mut found = ContainsKey(false);
        event.record(&mut found);
        if found.0 {
            let metadata = event.metadata();
            self.0
                .lock()
                .unwrap()
                .push((metadata.target(), *metadata.level()));
        }
    }
}

#[tokio::test]
async fn h08_provider_controlled_text_does_not_disclose_the_credential() {
    use tracing::instrument::WithSubscriber;

    let (url, server) = serve_ws(None, |mut ws, _| async move {
        accept_setup(&mut ws).await;
        send_json(&mut ws, json!({
            "usageMetadata": {"totalTokenCount": 7, "untrusted": KEY},
            "serverContent": {
                "modelTurn": {"parts": [
                    {"inlineData": {"mimeType": format!("audio/{KEY}"), "data": "AQA="}},
                    {"inlineData": {"mimeType": format!("audio/pcm;rate={KEY}"), "data": "AQA="}}
                ]},
                "inputTranscription": {"text": format!("heard {KEY}")},
                "outputTranscription": {"text": format!("said {KEY}")}
            }
        })).await;
        send_json(
            &mut ws,
            json!({"error": {"code": 400, "message": format!("API key not valid: {KEY}")}}),
        )
        .await;
    })
    .await;
    let voices = json!({"voices": [{
        "id": KEY, "languageCode": "ru", "gender": KEY, "description": KEY
    }, {
        "id": "example", "displayName": KEY, "languageCode": format!("ru-{KEY}")
    }]});
    let (rest, _) = serve_http(
        None,
        vec![http_response(
            "200 OK",
            "Content-Type: application/json\r\n",
            &voices.to_string(),
        )],
    )
    .await;
    let trace = KeyTrace::default();

    let (events, voices) = async {
        let mut connected = connect(&url).await.unwrap();
        let events = next_events(&mut connected).await;
        let voices = kind(&[])
            .voices(
                &provider(Some(&url), Some(&rest)),
                "ru",
                &Credential::new(KEY),
            )
            .await;
        (events, voices)
    }
    .with_subscriber(trace.clone())
    .await;
    server.await.unwrap();

    let mut leaks = Vec::new();
    for event in events {
        match event {
            Ok(SessionEvent::Warning(text)) if text.contains(KEY) => leaks.push("audio warning"),
            Ok(SessionEvent::Heard(text) | SessionEvent::Said(text)) if text.contains(KEY) => {
                leaks.push("transcript");
            }
            Err(error) if error.message.contains(KEY) => leaks.push("session error"),
            _ => {}
        }
    }
    match voices {
        Ok(voices) if format!("{voices:?}").contains(KEY) => leaks.push("voice catalog"),
        Err(error) if error.message.contains(KEY) => leaks.push("voice catalog error"),
        _ => {}
    }
    if trace
        .0
        .lock()
        .unwrap()
        .iter()
        .any(|(target, _)| *target != "tungstenite::handshake::client")
    {
        leaks.push("diagnostic trace");
    }
    assert!(leaks.is_empty(), "credential disclosed through {leaks:?}");
}

#[tokio::test]
async fn m15_goaway_deadline_rejects_buffered_late_audio_and_cannot_be_extended() {
    let mut late_audio = Vec::new();
    for duplicate in [false, true] {
        let (send_duplicate, duplicate_time) = oneshot::channel();
        let (duplicate_sent, written) = oneshot::channel();
        let (release, late) = oneshot::channel();
        let (url, server) = serve_ws(None, move |mut ws, _| async move {
            accept_setup(&mut ws).await;
            send_json(&mut ws, json!({"goAway": {"timeLeft": "0.2s"}})).await;
            if duplicate {
                duplicate_time.await.unwrap();
                send_json(&mut ws, json!({"goAway": {"timeLeft": "5s"}})).await;
                duplicate_sent.send(()).unwrap();
            }
            late.await.unwrap();
            send_json(
                &mut ws,
                json!({"serverContent": {"modelTurn": {"parts": [
                    {"inlineData": {"mimeType": "audio/pcm", "data": "AQA="}}
                ]}}}),
            )
            .await;
            let _ = ws.close(None).await;
        })
        .await;
        let mut connected = connect(&url).await.unwrap();
        assert_eq!(
            connected.events.next().await,
            Some(Ok(SessionEvent::GoAway))
        );
        tokio::time::pause();
        if duplicate {
            tokio::time::advance(Duration::from_millis(100)).await;
            send_duplicate.send(()).unwrap();
            written.await.unwrap();
            // Let the client read the duplicate while the original drain is
            // open. It can suppress the duplicate notification.
            let _ = tokio::time::timeout(Duration::from_millis(30), connected.events.next()).await;
            tokio::time::advance(Duration::from_millis(150)).await;
        } else {
            tokio::time::advance(Duration::from_millis(250)).await;
        }
        release.send(()).unwrap();
        server.await.unwrap();
        late_audio.push(
            next_events(&mut connected)
                .await
                .iter()
                .any(|e| matches!(e, Ok(SessionEvent::Audio(_)))),
        );
        tokio::time::resume();
    }
    assert_eq!(
        late_audio,
        [false, false],
        "audio delivered after the original cutoff with and without a duplicate GoAway"
    );
}

#[tokio::test]
async fn m16_finite_goaway_duration_beyond_duration_range_does_not_panic() {
    let (url, server) = serve_ws(None, |mut ws, _| async move {
        accept_setup(&mut ws).await;
        send_json(
            &mut ws,
            json!({"goAway": {"timeLeft": "184467440737095516160s"}}),
        )
        .await;
    })
    .await;
    let mut connected = connect(&url).await.unwrap();
    let reader = tokio::spawn(async move { connected.events.next().await });
    server.await.unwrap();
    let result = reader.await;
    assert!(
        matches!(result, Ok(Some(Ok(SessionEvent::GoAway)))),
        "expected GoAway, got {result:?}"
    );
}

#[tokio::test]
async fn m17_quota_results_are_retryable_and_policy_closes_distinguish_credentials() {
    let reason = "API key quota exceeded";
    let (base, _) = serve_http(
        None,
        vec![http_response("429 Too Many Requests", "", reason)],
    )
    .await;
    let url = base.replace("http://", "ws://");
    let upgrade = connect(&url).await.err().unwrap().kind;

    let (url, server) = serve_ws(None, move |mut ws, _| async move {
        accept_setup(&mut ws).await;
        send_json(
            &mut ws,
            json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED", "message": reason}}),
        )
        .await;
    })
    .await;
    let mut connected = connect(&url).await.unwrap();
    let structured = connected.events.next().await.unwrap().unwrap_err().kind;
    server.await.unwrap();

    let mut closes = Vec::new();
    for reason in [
        "invalid credentials",
        "Session closed due to client inactivity.",
    ] {
        let (url, server) = serve_ws(None, move |mut ws, _| async move {
            accept_setup(&mut ws).await;
            ws.close(Some(CloseFrame {
                code: CloseCode::Policy,
                reason: reason.into(),
            }))
            .await
            .unwrap();
        })
        .await;
        let mut connected = connect(&url).await.unwrap();
        closes.push(
            connected
                .events
                .next()
                .await
                .unwrap()
                .unwrap_err()
                .kind
                .is_fatal(),
        );
        server.await.unwrap();
    }
    assert_eq!(
        (upgrade, structured, closes),
        (Kind::Quota, Kind::Quota, vec![true, false]),
        "upgrade, structured error, and policy-close classification"
    );
}

#[tokio::test]
async fn m18_setup_ack_preserves_coalesced_fields_and_rejects_a_scalar() {
    let (url, server) = serve_ws(None, |mut ws, _| async move {
        recv_json(&mut ws).await;
        send_json(
            &mut ws,
            json!({
                "setupComplete": {},
                "serverContent": {"outputTranscription": {"text": "from the acknowledgement"}},
                "goAway": {"timeLeft": "5s"}
            }),
        )
        .await;
        ws.close(None).await.unwrap();
    })
    .await;
    let mut connected = connect(&url).await.unwrap();
    let events = next_events(&mut connected).await;
    server.await.unwrap();

    let (url, server) = serve_ws(None, |mut ws, _| async move {
        recv_json(&mut ws).await;
        send_json(&mut ws, json!({"setupComplete": true})).await;
        ws.close(None).await.unwrap();
    })
    .await;
    let scalar_rejected = connect(&url).await.is_err();
    server.await.unwrap();

    assert_eq!(
        (
            events.contains(&Ok(SessionEvent::Said("from the acknowledgement".into()))),
            events.contains(&Ok(SessionEvent::GoAway)),
            scalar_rejected
        ),
        (true, true, true),
        "coalesced transcript and GoAway delivered, scalar acknowledgement rejected"
    );
}

#[tokio::test]
async fn r05_persistent_chunked_upgrade_errors_keep_their_http_classification() {
    let mut observed = Vec::new();
    for status in ["401 Unauthorized", "429 Too Many Requests"] {
        let (url, listener) = listen("ws").await;
        let (sent, written) = oneshot::channel();
        let (release, hold) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            let response = format!(
                "HTTP/1.1 {status}\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n4\r\nbody\r\n0\r\n\r\n"
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            sent.send(()).unwrap();
            let _ = hold.await;
        });
        let connection = tokio::spawn(async move { connect(&url).await });
        written.await.unwrap();
        tokio::time::pause();
        let start = tokio::time::Instant::now();
        let result = tokio::time::timeout(Duration::from_secs(11), connection)
            .await
            .unwrap()
            .unwrap();
        let prompt = start.elapsed() < Duration::from_secs(1);
        tokio::time::resume();
        release.send(()).unwrap();
        server.await.unwrap();
        let error = result.err().expect("HTTP upgrade was rejected");
        observed.push((error.kind, prompt));
    }
    assert_eq!(
        observed,
        [(Kind::InvalidKey, true), (Kind::Quota, true)],
        "both terminating chunks must be sufficient to classify the response promptly"
    );
}

#[tokio::test]
async fn r17_late_buffered_audio_is_discarded_with_a_warning() {
    use base64::Engine;

    let (release, send_late_audio) = oneshot::channel();
    let (url, server) =
        serve_ws(None, move |mut ws, _| async move {
            accept_setup(&mut ws).await;
            send_json(&mut ws, json!({"goAway": {"timeLeft": "0.2s"}})).await;
            send_late_audio.await.unwrap();
            let data = base64::engine::general_purpose::STANDARD.encode([0_u8; 4800]);
            send_json(&mut ws, json!({"serverContent": {
            "outputTranscription": {"text": KEY},
            "modelTurn": {"parts": [{"inlineData": {"mimeType": "audio/pcm", "data": data}}]}
        }})).await;
            let _ = ws.close(None).await;
        })
        .await;
    let mut connected = connect(&url).await.unwrap();
    assert_eq!(
        connected.events.next().await,
        Some(Ok(SessionEvent::GoAway))
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(250)).await;
    release.send(()).unwrap();
    server.await.unwrap();

    let events = next_events(&mut connected).await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Ok(SessionEvent::Audio(_)))),
        "late audio passed the drain cutoff"
    );
    assert!(
        events.iter().any(|e| {
            let Ok(SessionEvent::Warning(message)) = e else {
                return false;
            };
            let lower = message.to_ascii_lowercase();
            (lower.contains("drop") || lower.contains("discard"))
                && (lower.contains("0.1") || lower.contains("100 ms"))
                && !message.contains(KEY)
        }),
        "no sanitized warning reported the 100 ms of discarded audio: {events:?}"
    );
}

#[tokio::test]
async fn r17_zero_time_goaway_preserves_output_in_the_same_frame() {
    let (url, server) = serve_ws(None, |mut ws, _| async move {
        accept_setup(&mut ws).await;
        send_json(&mut ws, json!({
            "serverContent": {
                "outputTranscription": {"text": "final words"},
                "modelTurn": {"parts": [{"inlineData": {"mimeType": "audio/pcm", "data": "AQA="}}]}
            },
            "goAway": {"timeLeft": "0s"}
        })).await;
        let _ = ws.close(None).await;
    })
    .await;
    let mut connected = connect(&url).await.unwrap();
    let events = next_events(&mut connected).await;
    server.await.unwrap();
    assert!(
        events.contains(&Ok(SessionEvent::Said("final words".into())))
            && events.contains(&Ok(SessionEvent::Audio(vec![1])))
            && events.contains(&Ok(SessionEvent::GoAway)),
        "the cutoff dropped fields already received in the GoAway frame: {events:?}"
    );
}

#[tokio::test]
async fn r18_empty_array_cannot_acknowledge_setup() {
    let (url, server) = serve_ws(None, |mut ws, _| async move {
        recv_json(&mut ws).await;
        send_json(&mut ws, json!({"setupComplete": []})).await;
        ws.close(None).await.unwrap();
    })
    .await;
    let result = connect(&url).await;
    server.await.unwrap();
    assert!(result.is_err(), "an empty JSON array acknowledged setup");
}

#[tokio::test]
async fn r18_bad_usage_count_does_not_invalidate_the_setup_acknowledgement() {
    let (url, server) = serve_ws(None, |mut ws, _| async move {
        recv_json(&mut ws).await;
        send_json(
            &mut ws,
            json!({
                "setupComplete": {},
                "usageMetadata": {"promptTokenCount": "unknown", "totalTokenCount": 3},
                "serverContent": {"outputTranscription": {"text": "ready"}}
            }),
        )
        .await;
        ws.close(None).await.unwrap();
    })
    .await;
    let result = connect(&url).await;
    server.await.unwrap();
    let mut connected =
        result.expect("the usage count must not invalidate the setup acknowledgement");
    assert!(
        next_events(&mut connected)
            .await
            .contains(&Ok(SessionEvent::Said("ready".into())))
    );
}

#[tokio::test]
async fn r18_bad_usage_counts_do_not_hide_audio_and_goaway() {
    let mut missing = Vec::new();
    for bad_count in [json!("unknown"), json!({}), json!([4])] {
        let count = bad_count.clone();
        let (url, server) = serve_ws(None, move |mut ws, _| async move {
            accept_setup(&mut ws).await;
            send_json(
                &mut ws,
                json!({
                    "usageMetadata": {"responseTokenCount": count, "totalTokenCount": 3},
                    "serverContent": {"modelTurn": {"parts": [
                        {"inlineData": {"mimeType": "audio/pcm", "data": "AQA="}}
                    ]}},
                    "goAway": {"timeLeft": "5s"}
                }),
            )
            .await;
            ws.close(None).await.unwrap();
        })
        .await;
        let mut connected = connect(&url).await.unwrap();
        let events = next_events(&mut connected).await;
        server.await.unwrap();
        if !events.contains(&Ok(SessionEvent::Audio(vec![1])))
            || !events.contains(&Ok(SessionEvent::GoAway))
        {
            missing.push((bad_count, events));
        }
    }
    assert!(
        missing.is_empty(),
        "bad usage counts suppressed coalesced audio or GoAway: {missing:?}"
    );
}

#[tokio::test]
async fn r18_bad_usage_count_does_not_hide_a_fatal_error() {
    let (url, server) = serve_ws(None, |mut ws, _| async move {
        accept_setup(&mut ws).await;
        send_json(
            &mut ws,
            json!({
                "usageMetadata": {"totalTokenCount": "unknown"},
                "error": {"code": 401, "message": "invalid API key"}
            }),
        )
        .await;
        ws.close(None).await.unwrap();
    })
    .await;
    let mut connected = connect(&url).await.unwrap();
    let events = next_events(&mut connected).await;
    server.await.unwrap();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Err(error) if error.kind == Kind::InvalidKey)),
        "the usage count hid the structured authentication failure: {events:?}"
    );
}
