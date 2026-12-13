//! Translation provider port: kinds, sessions, capabilities and errors.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::config::Provider;
use crate::credential::Credential;

/// Features a provider kind supports; frontends and validation use them.
#[allow(clippy::struct_excessive_bools)] // independent feature flags
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Capabilities {
    /// Translated speech audio; `false` means transcripts only.
    pub speech_output: bool,
    pub voice_selection: bool,
    /// Translated speech mimics each speaker's voice when no voice is selected.
    pub voice_replication: bool,
    /// Echo speech that is already in the target language.
    pub echo: bool,
    pub source_auto_detect: bool,
    pub source_selection: bool,
    pub target_languages: TargetLanguages,
}

impl Capabilities {
    /// A source language must be set in every direction.
    pub fn requires_source_language(&self) -> bool {
        !self.source_auto_detect
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetLanguages {
    Fixed(Vec<Language>),
    Any,
}

impl TargetLanguages {
    pub fn supports(&self, code: &str) -> bool {
        match self {
            Self::Fixed(list) => list.iter().any(|l| l.code == code),
            Self::Any => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Language {
    pub code: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Voice {
    pub name: String,
    pub language: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gender: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Effective endpoints of a provider instance, after defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoints {
    pub session: String,
    /// `None` when the provider has no REST base (REST operations are unsupported).
    pub rest: Option<String>,
}

/// What a direction asks of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionConfig {
    pub target: String,
    pub source_language: Option<String>,
    pub echo: bool,
    pub voice: Option<String>,
}

/// Something a session reports.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    /// Translated speech, 24 kHz s16le mono.
    Audio(Vec<i16>),
    /// Recognized source text.
    Heard(String),
    /// Translated text.
    Said(String),
    TurnComplete,
    /// The current turn was interrupted; its unplayed audio is obsolete.
    Interrupted,
    /// The service will close the session soon. The events keep delivering the session's
    /// output until it closes or its remaining time (at most 5 s) runs out, then end; output
    /// arriving later is dropped.
    GoAway,
    /// Non-fatal problem, for example a dropped malformed audio part.
    Warning(String),
}

/// An open session. Audio in is 16 kHz s16le mono; events arrive through [`SessionEvents`].
#[async_trait]
pub trait TranslatorSession: Send {
    async fn send_audio(&mut self, pcm: &[i16]) -> Result<(), ProviderError>;
    /// Signals the end of an utterance.
    async fn end_stream(&mut self) -> Result<(), ProviderError>;
    async fn close(&mut self);
}

#[async_trait]
pub trait SessionEvents: Send {
    /// The next event; `None` once the session has closed normally.
    async fn next(&mut self) -> Option<Result<SessionEvent, ProviderError>>;
}

pub struct Connected {
    pub session: Box<dyn TranslatorSession>,
    pub events: Box<dyn SessionEvents>,
}

/// An implementation type of translation providers (`gemini-live`, ...).
#[async_trait]
pub trait ProviderKind: Send + Sync {
    fn id(&self) -> &'static str;
    fn capabilities(&self) -> Capabilities;
    /// Kind-specific checks of a provider entry; messages name the offending field.
    fn validate_instance(&self, provider: &Provider) -> Vec<String>;
    fn endpoints(&self, provider: &Provider) -> Endpoints;
    /// Effective model id of a provider entry.
    fn model(&self, provider: &Provider) -> String;
    async fn connect(
        &self,
        provider: &Provider,
        config: &SessionConfig,
        key: &Credential,
    ) -> Result<Connected, ProviderError>;
    /// Checks the key along the path a session uses, without sending audio.
    async fn verify(&self, provider: &Provider, key: &Credential) -> Result<(), ProviderError>;
    async fn voices(
        &self,
        provider: &Provider,
        language: &str,
        key: &Credential,
    ) -> Result<Vec<Voice>, ProviderError>;
}

/// Provider kinds compiled into the app, by kind id.
#[derive(Default, Clone)]
pub struct ProviderRegistry {
    kinds: HashMap<&'static str, Arc<dyn ProviderKind>>,
}

impl ProviderRegistry {
    pub fn register(&mut self, kind: Arc<dyn ProviderKind>) {
        self.kinds.insert(kind.id(), kind);
    }

    pub fn get(&self, id: &str) -> Option<&Arc<dyn ProviderKind>> {
        self.kinds.get(id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{kind}: {message}")]
pub struct ProviderError {
    pub kind: ProviderErrorKind,
    /// Sanitized: never contains the key value.
    pub message: String,
}

impl ProviderError {
    pub fn new(kind: ProviderErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderErrorKind {
    InvalidKey,
    PermissionDenied,
    /// Model or session configuration rejected.
    ModelConfig,
    Quota,
    /// Network, TLS or timeout.
    Network,
    /// Server-side failure or close, for example inactivity or an internal error.
    Server,
    Unsupported,
}

impl ProviderErrorKind {
    /// Retrying cannot help: the run stops.
    pub fn is_fatal(self) -> bool {
        matches!(
            self,
            Self::InvalidKey | Self::PermissionDenied | Self::ModelConfig | Self::Unsupported
        )
    }
}

impl std::fmt::Display for ProviderErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidKey => "invalid key",
            Self::PermissionDenied => "permission denied",
            Self::ModelConfig => "model or configuration error",
            Self::Quota => "quota exceeded",
            Self::Network => "network or TLS error",
            Self::Server => "server error",
            Self::Unsupported => "unsupported",
        })
    }
}
