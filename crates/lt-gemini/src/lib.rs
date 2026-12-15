//! `gemini-live` provider kind: Gemini Live Translate over the Live API WebSocket, preset
//! voices over REST.

mod connector;
mod errors;
mod languages;
mod session;
mod voices;
mod wire;

#[cfg(test)]
mod tests;

use async_trait::async_trait;
use lt_core::Credential;
use lt_core::config::{GEMINI_KIND, Provider};
use lt_core::provider::{
    Capabilities, Connected, Endpoints, Language, ProviderError, ProviderErrorKind, ProviderKind,
    SessionConfig, TargetLanguages, Voice,
};

pub use connector::Connector;

const DEFAULT_ENDPOINT: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
const DEFAULT_REST: &str = "https://generativelanguage.googleapis.com";
const DEFAULT_MODEL: &str = "gemini-4-live-translate";
/// Target language of the key check session.
const VERIFY_TARGET: &str = "en";

pub struct GeminiLiveKind {
    connector: Connector,
}

impl GeminiLiveKind {
    pub fn new(connector: Connector) -> Self {
        Self { connector }
    }
}

/// The model id with exactly one `models/` prefix.
fn model(provider: &Provider) -> String {
    let mut id = provider.model.as_deref().unwrap_or(DEFAULT_MODEL);
    while let Some(rest) = id.strip_prefix("models/") {
        id = rest;
    }
    format!("models/{id}")
}

#[async_trait]
impl ProviderKind for GeminiLiveKind {
    fn id(&self) -> &'static str {
        GEMINI_KIND
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            speech_output: true,
            voice_selection: true,
            voice_replication: true,
            echo: true,
            source_auto_detect: true,
            source_selection: false,
            target_languages: TargetLanguages::Fixed(
                languages::LANGUAGES
                    .iter()
                    .map(|(code, name)| Language {
                        code: (*code).into(),
                        name: (*name).into(),
                    })
                    .collect(),
            ),
        }
    }

    fn validate_instance(&self, provider: &Provider) -> Vec<String> {
        let id = model(provider);
        let id = &id["models/".len()..];
        if id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        {
            vec![format!(
                "model `{}` is not a valid model id",
                provider.model.as_deref().unwrap_or_default()
            )]
        } else {
            Vec::new()
        }
    }

    fn endpoints(&self, provider: &Provider) -> Endpoints {
        let rest = match (&provider.rest_endpoint, &provider.session_endpoint) {
            (Some(rest), _) => Some(rest.clone()),
            (None, None) => Some(DEFAULT_REST.to_owned()),
            // Never send the key of a custom endpoint to Google's default REST base.
            (None, Some(_)) => None,
        };
        Endpoints {
            session: provider
                .session_endpoint
                .clone()
                .unwrap_or_else(|| DEFAULT_ENDPOINT.to_owned()),
            rest,
        }
    }

    fn model(&self, provider: &Provider) -> String {
        model(provider)
    }

    async fn connect(
        &self,
        provider: &Provider,
        config: &SessionConfig,
        key: &Credential,
    ) -> Result<Connected, ProviderError> {
        session::open(
            &self.connector,
            &self.endpoints(provider).session,
            &model(provider),
            config,
            key,
        )
        .await
    }

    async fn verify(&self, provider: &Provider, key: &Credential) -> Result<(), ProviderError> {
        let config = SessionConfig {
            target: VERIFY_TARGET.into(),
            source_language: None,
            echo: false,
            voice: None,
        };
        let mut connected = self.connect(provider, &config, key).await?;
        connected.session.close().await;
        Ok(())
    }

    async fn voices(
        &self,
        provider: &Provider,
        language: &str,
        key: &Credential,
    ) -> Result<Vec<Voice>, ProviderError> {
        let Some(rest) = self.endpoints(provider).rest else {
            return Err(ProviderError::new(
                ProviderErrorKind::Unsupported,
                "voices are unsupported for a provider with a custom endpoint and no `rest_endpoint`",
            ));
        };
        voices::list(&self.connector, &rest, language, key).await
    }
}
