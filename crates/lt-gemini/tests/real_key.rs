//! Manual check against the real service; see docs/development.md, "Checking a real key".
//! Ignored by default: it sends the key in `GEMINI_API_KEY_FREE` to Google.

use lt_core::Credential;
use lt_core::config::Config;
use lt_core::provider::ProviderKind;
use lt_gemini::{Connector, GeminiLiveKind};

#[tokio::test]
#[ignore = "talks to the real Gemini API with a key from the environment"]
#[allow(deprecated)] // ring provider, see the design
async fn real_key_verifies_and_lists_voices() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let key =
        Credential::new(std::env::var("GEMINI_API_KEY_FREE").expect("GEMINI_API_KEY_FREE is set"));
    let gemini = GeminiLiveKind::new(Connector::new().unwrap());
    let provider = &Config::default().providers["gemini"];
    gemini.verify(provider, &key).await.unwrap();
    let voices = gemini.voices(provider, "ru", &key).await.unwrap();
    assert_ne!(voices, []);
}
