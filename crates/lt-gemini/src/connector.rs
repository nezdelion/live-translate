//! WebSocket and REST clients shared by sessions, verification and voices.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use lt_core::Credential;
use lt_core::provider::{ProviderError, ProviderErrorKind};
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use url::{Host, Url};

use crate::errors;

pub(crate) type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub(crate) const KEY_HEADER: &str = "x-goog-api-key";
const REST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FRAME: usize = 16 << 20;
const MAX_MESSAGE: usize = 32 << 20;

/// The sensitive value of the key header.
pub(crate) fn key_header(key: &Credential) -> Result<HeaderValue, ProviderError> {
    let mut value = HeaderValue::from_str(key.expose()).map_err(|_| {
        errors::error(
            ProviderErrorKind::InvalidKey,
            "key contains invalid characters",
            key,
        )
    })?;
    value.set_sensitive(true);
    Ok(value)
}

/// TLS and HTTP clients. Needs the process-wide rustls crypto provider to be installed.
#[derive(Clone)]
pub struct Connector {
    /// WebSocket TLS: webpki roots.
    tls: Arc<rustls::ClientConfig>,
    /// REST: platform verifier, never follows redirects.
    rest: reqwest::Client,
    /// REST to plain-text loopback endpoints: no proxy, `localhost` pinned to 127.0.0.1.
    rest_local: reqwest::Client,
}

impl Connector {
    pub fn new() -> Result<Self, String> {
        Self::with_roots(&[])
    }

    /// Like [`Connector::new`], also trusting `extra` roots.
    pub(crate) fn with_roots(extra: &[CertificateDer<'static>]) -> Result<Self, String> {
        let mut roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        for cert in extra {
            roots.add(cert.clone()).map_err(|e| e.to_string())?;
        }
        let tls = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let certs = extra
            .iter()
            .map(|c| reqwest::Certificate::from_der(c))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let rest = || {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(REST_TIMEOUT)
                .tls_certs_merge(certs.clone())
        };
        Ok(Self {
            tls: Arc::new(tls),
            rest: rest().build().map_err(|e| e.to_string())?,
            rest_local: rest()
                .no_proxy()
                .resolve("localhost", SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
                .build()
                .map_err(|e| e.to_string())?,
        })
    }

    pub(crate) fn rest(&self, url: &Url) -> &reqwest::Client {
        if url.scheme() == "http" {
            &self.rest_local
        } else {
            &self.rest
        }
    }

    /// Opens a WebSocket with the key header. Connects directly (never through a proxy);
    /// a plain-text endpoint must turn out to be a loopback peer.
    pub(crate) async fn websocket(
        &self,
        endpoint: &str,
        key: &Credential,
    ) -> Result<Ws, ProviderError> {
        let network = |message: String| errors::error(ProviderErrorKind::Network, &message, key);
        let url = Url::parse(endpoint).map_err(|e| network(format!("invalid endpoint: {e}")))?;
        let port = url
            .port_or_known_default()
            .expect("ws and wss have default ports");
        let tcp = match url.host() {
            Some(Host::Domain(domain)) => TcpStream::connect((domain, port)).await,
            Some(Host::Ipv4(ip)) => TcpStream::connect((ip, port)).await,
            Some(Host::Ipv6(ip)) => TcpStream::connect((ip, port)).await,
            None => return Err(network("endpoint has no host".into())),
        }
        .map_err(|e| network(format!("cannot connect to {endpoint}: {e}")))?;
        let plain = url.scheme() == "ws";
        if plain && !tcp.peer_addr().is_ok_and(|a| a.ip().is_loopback()) {
            return Err(network(format!("{endpoint} is not a loopback address")));
        }

        let stream = if plain {
            MaybeTlsStream::Plain(tcp)
        } else {
            let host = url
                .host_str()
                .ok_or_else(|| network("endpoint has no host".into()))?;
            let server_name = ServerName::try_from(host.to_owned())
                .map_err(|e| network(format!("invalid host `{host}`: {e}")))?;
            let tls = TlsConnector::from(self.tls.clone())
                .connect(server_name, tcp)
                .await
                .map_err(|e| network(format!("TLS handshake failed: {e}")))?;
            MaybeTlsStream::Rustls(tls)
        };

        let mut request = endpoint
            .into_client_request()
            .map_err(|e| errors::from_ws(&e, key))?;
        request.headers_mut().insert(KEY_HEADER, key_header(key)?);
        let config = WebSocketConfig::default()
            .max_frame_size(Some(MAX_FRAME))
            .max_message_size(Some(MAX_MESSAGE));
        let (ws, _) = tokio_tungstenite::client_async_with_config(request, stream, Some(config))
            .await
            .map_err(|e| errors::from_ws(&e, key))?;
        Ok(ws)
    }
}
