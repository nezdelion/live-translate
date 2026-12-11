//! Classification of Gemini failures and removal of the key from their texts.

use lt_core::Credential;
use lt_core::provider::{ProviderError, ProviderErrorKind as Kind};
use tokio_tungstenite::tungstenite;

/// Builds an error whose message never contains the key value.
pub(crate) fn error(kind: Kind, message: &str, key: &Credential) -> ProviderError {
    ProviderError::new(kind, key.redact(message))
}

/// From an HTTP status (upgrade or REST response) and its body or reason.
pub(crate) fn from_status(status: u16, text: &str, key: &Credential) -> ProviderError {
    let kind = match status {
        401 => Kind::InvalidKey,
        403 => Kind::PermissionDenied,
        404 => Kind::ModelConfig,
        429 => Kind::Quota,
        400 => {
            if is_invalid_key_text(text) {
                Kind::InvalidKey
            } else {
                by_text(text).unwrap_or(Kind::ModelConfig)
            }
        }
        300..=399 => Kind::Network,
        _ => by_text(text).unwrap_or(Kind::Server),
    };
    error(kind, &format!("HTTP {status}: {text}"), key)
}

/// From a close frame; `None` for a normal close.
pub(crate) fn from_close(code: u16, reason: &str, key: &Credential) -> Option<ProviderError> {
    let kind = match code {
        1000 => return None,
        1007 => by_text(reason).unwrap_or(Kind::ModelConfig),
        _ => by_text(reason).unwrap_or(Kind::Server),
    };
    Some(error(
        kind,
        &format!("closed by the service ({code}): {reason}"),
        key,
    ))
}

/// From a structured `error` frame (`code`, `status`, `message`).
pub(crate) fn from_frame(
    code: Option<u16>,
    status: Option<&str>,
    message: &str,
    key: &Credential,
) -> ProviderError {
    let kind = status
        .and_then(|s| by_rpc_status(s, message))
        .or_else(|| code.and_then(|c| by_frame_code(c, message)))
        .or_else(|| by_text(message))
        .unwrap_or(Kind::Server);
    let status = status.unwrap_or("error");
    error(kind, &format!("{status}: {message}"), key)
}

fn by_rpc_status(status: &str, message: &str) -> Option<Kind> {
    match status.to_ascii_uppercase().as_str() {
        "UNAUTHENTICATED" => Some(Kind::InvalidKey),
        "PERMISSION_DENIED" => Some(Kind::PermissionDenied),
        "RESOURCE_EXHAUSTED" => Some(Kind::Quota),
        "NOT_FOUND" => Some(Kind::ModelConfig),
        "INVALID_ARGUMENT" => Some(if is_invalid_key_text(message) {
            Kind::InvalidKey
        } else {
            Kind::ModelConfig
        }),
        _ => None,
    }
}

fn by_frame_code(code: u16, message: &str) -> Option<Kind> {
    match code {
        401 => Some(Kind::InvalidKey),
        403 => Some(Kind::PermissionDenied),
        404 => Some(Kind::ModelConfig),
        429 => Some(Kind::Quota),
        400 => Some(if is_invalid_key_text(message) {
            Kind::InvalidKey
        } else {
            Kind::ModelConfig
        }),
        _ => None,
    }
}

/// From a WebSocket transport failure.
pub(crate) fn from_ws(e: &tungstenite::Error, key: &Credential) -> ProviderError {
    match e {
        tungstenite::Error::Http(response) => {
            let body = response
                .body()
                .as_deref()
                .map_or_default(String::from_utf8_lossy);
            from_status(response.status().as_u16(), &body, key)
        }
        _ => error(Kind::Network, &e.to_string(), key),
    }
}

fn is_invalid_key_text(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "api key not valid",
        "invalid api key",
        "api_key_invalid",
        "api key expired",
        "expired api key",
        "invalid credentials",
        "unauthenticated",
    ]
    .iter()
    .any(|w| text.contains(w))
}

/// Recognizes the kind from the words the service uses in reasons and statuses.
fn by_text(text: &str) -> Option<Kind> {
    let text = text.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    if has(&["quota", "resource_exhausted", "rate limit"]) {
        Some(Kind::Quota)
    } else if is_invalid_key_text(&text) {
        Some(Kind::InvalidKey)
    } else if has(&["permission", "denied"]) {
        Some(Kind::PermissionDenied)
    } else if has(&[
        "not found",
        "not_found",
        "invalid_argument",
        "invalid argument",
        "unsupported model",
    ]) {
        Some(Kind::ModelConfig)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SENTINEL: &str = "AIzaSentinel-0123456789";

    fn key() -> Credential {
        Credential::new(SENTINEL)
    }

    #[test]
    fn upgrade_statuses() {
        for (status, kind) in [
            (401, Kind::InvalidKey),
            (403, Kind::PermissionDenied),
            (404, Kind::ModelConfig),
            (429, Kind::Quota),
            (500, Kind::Server),
            (302, Kind::Network),
        ] {
            assert_eq!(from_status(status, "", &key()).kind, kind, "{status}");
        }
        assert_eq!(
            from_status(
                400,
                "API key not valid. Please pass a valid API key.",
                &key()
            )
            .kind,
            Kind::InvalidKey
        );
    }

    #[test]
    fn close_codes() {
        let cases = [
            (
                1007,
                "API key not valid. Please pass a valid API key.",
                Some(Kind::InvalidKey),
            ),
            (
                1007,
                "Request contains an invalid argument.",
                Some(Kind::ModelConfig),
            ),
            (
                1008,
                "Session closed due to client inactivity.",
                Some(Kind::Server),
            ),
            (
                1008,
                "The caller does not have permission",
                Some(Kind::PermissionDenied),
            ),
            (1011, "Internal error encountered.", Some(Kind::Server)),
            (1011, "You exceeded your current quota", Some(Kind::Quota)),
            (1000, "", None),
        ];
        for (code, reason, kind) in cases {
            assert_eq!(
                from_close(code, reason, &key()).map(|e| e.kind),
                kind,
                "{code} {reason}"
            );
        }
    }

    #[test]
    fn error_frames() {
        let cases = [
            (
                Some(400),
                Some("INVALID_ARGUMENT"),
                "API key not valid.",
                Kind::InvalidKey,
            ),
            (
                Some(403),
                Some("PERMISSION_DENIED"),
                "Forbidden.",
                Kind::PermissionDenied,
            ),
            (
                Some(404),
                Some("NOT_FOUND"),
                "models/x is not found",
                Kind::ModelConfig,
            ),
            (
                Some(429),
                Some("RESOURCE_EXHAUSTED"),
                "Too many requests.",
                Kind::Quota,
            ),
            (Some(503), None, "Unavailable.", Kind::Server),
        ];
        for (code, status, message, kind) in cases {
            assert_eq!(
                from_frame(code, status, message, &key()).kind,
                kind,
                "{message}"
            );
        }
    }

    #[test]
    fn echoed_key_is_redacted() {
        let reason = format!("API key not valid: {SENTINEL}");
        for e in [
            from_status(400, &reason, &key()),
            from_close(1007, &reason, &key()).unwrap(),
            from_frame(None, None, &reason, &key()),
        ] {
            assert!(!e.message.contains(SENTINEL), "{}", e.message);
            assert!(e.message.contains("[redacted]"), "{}", e.message);
        }
    }
}
