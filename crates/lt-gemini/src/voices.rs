//! Preset voices over REST: `GET {rest}/v1beta/voices?type=prebuilt`.

use lt_core::Credential;
use lt_core::provider::{ProviderError, ProviderErrorKind, Voice};
use serde::Deserialize;
use url::Url;

use crate::connector::{Connector, KEY_HEADER, key_header};
use crate::errors;

#[derive(Default, Deserialize)]
#[serde(default)]
struct Page {
    voices: Vec<Entry>,
    #[serde(alias = "nextPageToken")]
    next_page_token: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Entry {
    id: String,
    #[serde(alias = "displayName")]
    display_name: String,
    #[serde(alias = "languageCode")]
    language_code: String,
    gender: Option<String>,
    description: Option<String>,
}

/// Voices whose language has the primary subtag of `language` (`ru` matches `ru-RU`).
pub(crate) async fn list(
    connector: &Connector,
    rest: &str,
    language: &str,
    key: &Credential,
) -> Result<Vec<Voice>, ProviderError> {
    let network =
        |e: &dyn std::fmt::Display| errors::error(ProviderErrorKind::Network, &e.to_string(), key);
    let url = Url::parse(&format!("{}/v1beta/voices", rest.trim_end_matches('/')))
        .map_err(|e| network(&e))?;
    let client = connector.rest(&url);
    let wanted = primary(language);
    let mut voices = Vec::new();
    let header = key_header(key)?;
    let mut token = String::new();
    loop {
        let mut request = client
            .get(url.clone())
            .header(KEY_HEADER, header.clone())
            .query(&[("type", "prebuilt")]);
        if !token.is_empty() {
            request = request.query(&[("page_token", &token)]);
        }
        let response = request.send().await.map_err(|e| network(&e))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(errors::from_status(status.as_u16(), &body, key));
        }
        let page: Page = response.json().await.map_err(|e| network(&e))?;
        voices.extend(
            page.voices
                .into_iter()
                .filter(|v| primary(&v.language_code) == wanted)
                .map(|v| Voice {
                    name: key.redact(if v.display_name.is_empty() {
                        &v.id
                    } else {
                        &v.display_name
                    }),
                    language: key.redact(&v.language_code),
                    gender: v.gender.map(|g| key.redact(&g)),
                    description: v.description.map(|d| key.redact(&d)),
                }),
        );
        if page.next_page_token.is_empty() {
            return Ok(voices);
        }
        token = page.next_page_token;
    }
}

fn primary(code: &str) -> String {
    code.split(['-', '_'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}
