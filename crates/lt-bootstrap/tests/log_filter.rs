use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use lt_core::Credential;
use lt_core::config::Config;
use lt_core::provider::{ProviderErrorKind, ProviderKind, SessionConfig, SessionEvent};
use lt_gemini::{Connector, GeminiLiveKind};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tracing::instrument::WithSubscriber;

const KEY: &str = "synthetic-r01-credential-0123456789";

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn r01_websocket_dependency_logs_never_record_the_credential() {
    lt_bootstrap::init_log_bridge().unwrap();
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let mut results = Vec::new();
    for directives in [
        "trace",
        "tungstenite=trace,tokio_tungstenite=trace",
        "[probe]=trace",
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("ws://{}/ws", listener.local_addr().unwrap());
        // Only the client task uses the capturing subscriber.
        let fake = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut saw_key = false;
            let mut ws = tokio_tungstenite::accept_hdr_async(
                stream,
                |request: &server::Request, response| {
                    saw_key = request
                        .headers()
                        .get("x-goog-api-key")
                        .is_some_and(|header| header == KEY);
                    Ok(response)
                },
            )
            .await
            .unwrap();
            let setup = ws.next().await.unwrap().unwrap();
            assert!(setup.to_text().unwrap().contains("\"setup\""));
            ws.send(Message::text(r#"{"setupComplete":{}}"#))
                .await
                .unwrap();
            ws.send(Message::text(
                serde_json::json!({
                    "serverContent": {"outputTranscription": {"text": format!("echoed {KEY}")}}
                })
                .to_string(),
            ))
            .await
            .unwrap();
            ws.close(Some(CloseFrame {
                code: CloseCode::Policy,
                reason: format!("permission denied for {KEY}").into(),
            }))
            .await
            .unwrap();
            saw_key
        });

        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(lt_bootstrap::log_filter(Some(directives)))
            .with_writer(move || writer.clone())
            .without_time()
            .with_ansi(false)
            .finish();
        tokio::time::timeout(
            Duration::from_secs(5),
            async {
                // A span enabled by a user directive must not re-enable dependency logs.
                let _probe = tracing::trace_span!("probe").entered();
                tracing::warn!(target: "lt_bootstrap", "bootstrap warning");
                log::warn!(target: "lt_gemini", "provider warning via log bridge");
                let mut config = Config::default();
                config.providers.get_mut("gemini").unwrap().session_endpoint = Some(endpoint);
                let gemini = GeminiLiveKind::new(Connector::new().unwrap());
                let mut connected = gemini
                    .connect(
                        &config.providers["gemini"],
                        &SessionConfig {
                            target: "ru".into(),
                            source_language: None,
                            echo: false,
                            voice: None,
                        },
                        &Credential::new(KEY),
                    )
                    .await
                    .unwrap();
                assert!(matches!(
                    connected.events.next().await,
                    Some(Ok(SessionEvent::Said(_)))
                ));
                assert!(matches!(
                    connected.events.next().await,
                    Some(Err(error)) if error.kind == ProviderErrorKind::PermissionDenied
                ));
            }
            .with_subscriber(subscriber),
        )
        .await
        .unwrap();
        assert!(
            fake.await.unwrap(),
            "fake server did not receive the key header"
        );

        let bytes = captured.0.lock().unwrap();
        let logs = String::from_utf8_lossy(&bytes);
        results.push((
            directives,
            !logs.contains(KEY),
            logs.contains("bootstrap warning"),
            logs.contains("provider warning via log bridge"),
        ));
    }
    assert_eq!(
        results,
        [
            ("trace", true, true, true),
            (
                "tungstenite=trace,tokio_tungstenite=trace",
                true,
                true,
                true
            ),
            ("[probe]=trace", true, true, true),
        ],
        "credential is absent and both warning sources remain visible"
    );
}
