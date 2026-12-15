//! Plain-text loopback endpoints are reached directly even when a proxy is configured.
//! Own test binary: it sets proxy variables for the whole process.

use futures_util::{SinkExt, StreamExt};
use lt_core::Credential;
use lt_core::config::Config;
use lt_core::provider::ProviderKind;
use lt_gemini::{Connector, GeminiLiveKind};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
#[allow(unsafe_code, deprecated)]
async fn loopback_endpoints_bypass_proxy() {
    // SAFETY: this binary has a single test; nothing reads the environment concurrently yet.
    unsafe {
        for var in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            std::env::set_var(var, "http://127.0.0.1:9");
        }
    }
    let _ = rustls::crypto::ring::default_provider().install_default();

    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_port = ws_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (tcp, _) = ws_listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        ws.next().await.unwrap().unwrap();
        ws.send(Message::text(r#"{"setupComplete": {}}"#))
            .await
            .unwrap();
        std::future::pending::<()>().await;
    });

    let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_port = http_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut tcp, _) = http_listener.accept().await.unwrap();
        let mut buf = [0; 4096];
        let _ = tcp.read(&mut buf).await.unwrap();
        let body = r#"{"voices": [{"display_name": "Kore", "language_code": "ru-RU"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        tcp.write_all(response.as_bytes()).await.unwrap();
    });

    let gemini = GeminiLiveKind::new(Connector::new().unwrap());
    let mut provider = Config::default().providers["gemini"].clone();
    provider.session_endpoint = Some(format!("ws://localhost:{ws_port}/ws"));
    provider.rest_endpoint = Some(format!("http://localhost:{http_port}"));
    let key = Credential::new("AIzaTestKey");
    gemini.verify(&provider, &key).await.unwrap();
    let voices = gemini.voices(&provider, "ru", &key).await.unwrap();
    assert_eq!(voices.len(), 1);
}
