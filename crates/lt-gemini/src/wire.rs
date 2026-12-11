//! Live API wire format (Gemini Developer API, v1beta).

use base64::Engine;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use lt_core::audio::{INPUT_RATE, OUTPUT_RATE};
use lt_core::provider::SessionConfig;
use serde::Deserialize;
use serde_json::json;

/// Largest accepted audio part after decoding.
pub(crate) const MAX_AUDIO_PART: usize = 8 << 20;

pub(crate) fn setup(model: &str, config: &SessionConfig) -> String {
    let mut generation = json!({
        "responseModalities": ["AUDIO"],
        "translationConfig": {
            "targetLanguageCode": config.target,
            "echoTargetLanguage": config.echo,
        },
    });
    if let Some(voice) = &config.voice {
        generation["speechConfig"] =
            json!({"voiceConfig": {"prebuiltVoiceConfig": {"voiceName": voice}}});
    }
    json!({"setup": {
        "model": model,
        "generationConfig": generation,
        "inputAudioTranscription": {},
        "outputAudioTranscription": {},
    }})
    .to_string()
}

pub(crate) fn audio(pcm: &[i16]) -> String {
    let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    json!({"realtimeInput": {"audio": {
        "data": STANDARD.encode(bytes),
        "mimeType": format!("audio/pcm;rate={INPUT_RATE}"),
    }}})
    .to_string()
}

pub(crate) fn audio_stream_end() -> String {
    json!({"realtimeInput": {"audioStreamEnd": true}}).to_string()
}

/// One server message; any combination of fields may be present.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ServerMessage {
    pub setup_complete: Option<SetupComplete>,
    pub server_content: Option<ServerContent>,
    pub go_away: Option<GoAway>,
    pub usage_metadata: Option<UsageMetadata>,
    pub error: Option<ErrorFrame>,
}

/// Object acknowledgement for session setup.
#[derive(Debug, Default)]
pub(crate) struct SetupComplete;

impl<'de> Deserialize<'de> for SetupComplete {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectOnly;

        impl<'de> serde::de::Visitor<'de> for ObjectOnly {
            type Value = SetupComplete;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(SetupComplete)
            }
        }

        deserializer.deserialize_map(ObjectOnly)
    }
}

/// Allowlisted numeric usage fields for debug logging.
#[derive(Debug, Default)]
pub(crate) struct UsageMetadata {
    pub prompt: Option<u64>,
    pub response: Option<u64>,
    pub candidates: Option<u64>,
    pub total: Option<u64>,
}

impl<'de> Deserialize<'de> for UsageMetadata {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let count = |key: &str| value.get(key).and_then(serde_json::Value::as_u64);
        Ok(Self {
            prompt: count("promptTokenCount"),
            response: count("responseTokenCount"),
            candidates: count("candidatesTokenCount"),
            total: count("totalTokenCount"),
        })
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ServerContent {
    pub model_turn: Option<Content>,
    pub input_transcription: Option<Transcription>,
    pub output_transcription: Option<Transcription>,
    pub turn_complete: bool,
    pub interrupted: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Content {
    pub parts: Vec<Part>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Part {
    pub inline_data: Option<Blob>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Blob {
    pub mime_type: String,
    pub data: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Transcription {
    pub text: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct GoAway {
    /// Protobuf duration, for example `"10s"` or `"1.5s"`.
    pub time_left: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct ErrorFrame {
    pub code: Option<u16>,
    pub status: Option<String>,
    pub message: String,
}

/// Parses a text or binary frame as UTF-8 JSON.
pub(crate) fn parse(bytes: &[u8]) -> Result<ServerMessage, String> {
    serde_json::from_slice(bytes).map_err(|e| format!("unparsable server message: {e}"))
}

/// Seconds of a protobuf JSON duration such as `"10s"`.
pub(crate) fn duration_secs(text: &str) -> Option<f64> {
    text.strip_suffix('s')?
        .parse()
        .ok()
        .filter(|s: &f64| s.is_finite() && *s >= 0.0)
}

/// Decodes a translated audio part; accepts only 24 kHz 16-bit mono PCM.
pub(crate) fn decode_audio(blob: &Blob) -> Result<Vec<i16>, String> {
    let mut params = blob.mime_type.split(';').map(str::trim);
    if params.next() != Some("audio/pcm") {
        return Err(format!("audio part of type `{}` dropped", blob.mime_type));
    }
    let rate = OUTPUT_RATE.to_string();
    for param in params.filter(|p| !p.is_empty()) {
        if let Some(other) = param.strip_prefix("rate=") {
            if other != rate {
                return Err(format!("audio part at rate {other} dropped"));
            }
        } else if let Some(channels) = param.strip_prefix("channels=") {
            if channels != "1" {
                return Err(format!("audio part with channels={channels} dropped"));
            }
        } else if let Some(format) = param.strip_prefix("format=") {
            if !format.eq_ignore_ascii_case("s16le") {
                return Err(format!("audio part with format={format} dropped"));
            }
        } else {
            return Err(format!(
                "audio part with unsupported parameter `{param}` dropped"
            ));
        }
    }
    let unpadded_len = blob.data.trim_end_matches('=').len();
    let max_encoded = MAX_AUDIO_PART.div_ceil(3) * 4;
    let decoded_len = (unpadded_len / 4) * 3 + (unpadded_len % 4).saturating_sub(1);
    if blob.data.len() > max_encoded || decoded_len > MAX_AUDIO_PART {
        return Err("audio part larger than 8 MiB dropped".to_owned());
    }
    // The service may use the standard or the URL-safe alphabet, with or without padding.
    let engine = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let standard = blob.data.replace('-', "+").replace('_', "/");
    let bytes = engine
        .decode(standard)
        .map_err(|_| "audio part with invalid base64 dropped".to_owned())?;
    if bytes.len() > MAX_AUDIO_PART {
        return Err("audio part larger than 8 MiB dropped".to_owned());
    }
    if bytes.len() % 2 != 0 {
        return Err("audio part with odd length dropped".to_owned());
    }
    Ok(bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect())
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    /// Python SDK 3.9 output (`LiveConnectParameters_to_mldev`, `send_realtime_input`).
    /// The SDK mixes `snake_case` and camelCase keys and uses URL-safe base64; the service
    /// accepts both spellings, so fixtures are compared after normalizing to camelCase.
    const SDK_SETUP_VOICE: &str = r#"{"setup": {"generationConfig": {"responseModalities": ["AUDIO"], "speechConfig": {"voice_config": {"prebuilt_voice_config": {"voice_name": "Kore"}}}, "translationConfig": {"echoTargetLanguage": false, "targetLanguageCode": "ru"}}, "inputAudioTranscription": {}, "model": "models/gemini-4-live-translate", "outputAudioTranscription": {}}}"#;
    const SDK_SETUP_NO_VOICE: &str = r#"{"setup": {"generationConfig": {"responseModalities": ["AUDIO"], "translationConfig": {"echoTargetLanguage": false, "targetLanguageCode": "ru"}}, "inputAudioTranscription": {}, "model": "models/gemini-4-live-translate", "outputAudioTranscription": {}}}"#;
    const SDK_AUDIO: &str = r#"{"realtime_input": {"audio": {"data": "AQD_fw==", "mime_type": "audio/pcm;rate=16000"}}}"#;
    const SDK_STREAM_END: &str = r#"{"realtime_input": {"audioStreamEnd": true}}"#;

    fn camel(value: Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(k, v)| {
                        let mut parts = k.split('_');
                        let mut key = parts.next().unwrap_or_default().to_owned();
                        for p in parts {
                            key.extend(p[..1].to_uppercase().chars().chain(p[1..].chars()));
                        }
                        (key, camel(v))
                    })
                    .collect(),
            ),
            other => other,
        }
    }

    fn normalized(text: &str) -> Value {
        let mut value = camel(serde_json::from_str(text).unwrap());
        if let Some(data) = value.pointer_mut("/realtimeInput/audio/data") {
            let bytes = decode_audio(&Blob {
                mime_type: "audio/pcm".into(),
                data: data.as_str().unwrap().into(),
            })
            .unwrap();
            *data = json!(bytes);
        }
        value
    }

    fn config(voice: Option<&str>) -> SessionConfig {
        SessionConfig {
            target: "ru".into(),
            source_language: None,
            echo: false,
            voice: voice.map(Into::into),
        }
    }

    #[test]
    fn client_messages_match_the_sdk() {
        let model = "models/gemini-4-live-translate";
        let cases = [
            (setup(model, &config(Some("Kore"))), SDK_SETUP_VOICE),
            (setup(model, &config(None)), SDK_SETUP_NO_VOICE),
            (audio(&[1, 0x7fff]), SDK_AUDIO),
            (audio_stream_end(), SDK_STREAM_END),
        ];
        for (ours, sdk) in cases {
            assert_eq!(normalized(&ours), normalized(sdk), "{ours}");
        }
    }

    #[test]
    fn mixed_message_with_unknown_fields() {
        let message = parse(
            br#"{"serverContent": {"modelTurn": {"parts": [{"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": "AQACAA=="}}]},
                 "outputTranscription": {"text": "privet"}, "turnComplete": true, "newField": 1},
                 "usageMetadata": {"totalTokenCount": 7}, "somethingNew": {"x": []}}"#,
        )
        .unwrap();
        let content = message.server_content.unwrap();
        let blob = content
            .model_turn
            .unwrap()
            .parts
            .remove(0)
            .inline_data
            .unwrap();
        assert_eq!(decode_audio(&blob), Ok(vec![1, 2]));
        assert_eq!(
            content.output_transcription.unwrap().text.as_deref(),
            Some("privet")
        );
        assert!(content.turn_complete && message.usage_metadata.is_some());
        assert!(message.setup_complete.is_none() && message.go_away.is_none());
    }

    #[test]
    fn duration_spellings() {
        for (text, expected) in [
            ("10s", Some(10.0)),
            ("0s", Some(0.0)),
            ("10", None),
            ("-1s", None),
            ("infs", None),
            ("NaNs", None),
        ] {
            assert_eq!(duration_secs(text), expected, "{text}");
        }
    }

    #[test]
    fn m19_pcm_rejects_incompatible_formats_and_accepts_exactly_eight_mib() {
        use base64::engine::general_purpose::STANDARD_NO_PAD;

        let incompatible: Vec<_> = [
            "audio/pcm;rate=24000;channels=2",
            "audio/pcm;rate=24000;format=f32le",
        ]
        .into_iter()
        .map(|mime| {
            decode_audio(&Blob {
                mime_type: mime.into(),
                data: "AQACAA==".into(),
            })
            .is_err()
        })
        .collect();
        let at_limit: Vec<_> = [STANDARD, STANDARD_NO_PAD]
            .into_iter()
            .map(|encoder| {
                decode_audio(&Blob {
                    mime_type: "audio/pcm;rate=24000;channels=1".into(),
                    data: encoder.encode(vec![0; MAX_AUDIO_PART]),
                })
                .map(|samples| samples.len())
            })
            .collect();

        assert_eq!(
            (incompatible, at_limit),
            (
                vec![true, true],
                vec![Ok(MAX_AUDIO_PART / 2), Ok(MAX_AUDIO_PART / 2)]
            ),
            "stereo and float PCM rejection, followed by padded and unpadded size limits"
        );
    }

    #[test]
    fn audio_validation() {
        let blob = |mime: &str, data: &str| Blob {
            mime_type: mime.into(),
            data: data.into(),
        };
        let cases = [
            (blob("audio/pcm;rate=24000", "AQACAA=="), Ok(vec![1, 2])),
            (blob("audio/pcm", "AQACAA"), Ok(vec![1, 2])),
            (blob("audio/pcm; rate=24000", "_____w=="), Ok(vec![-1, -1])),
            (
                blob("audio/pcm;rate=16000", "AQACAA=="),
                Err("audio part at rate 16000 dropped"),
            ),
            (
                blob("audio/wav", "AQACAA=="),
                Err("audio part of type `audio/wav` dropped"),
            ),
            (
                blob("audio/pcm", "AQAC"),
                Err("audio part with odd length dropped"),
            ),
            (
                blob("audio/pcm", "not base64!"),
                Err("audio part with invalid base64 dropped"),
            ),
        ];
        for (blob, expected) in cases {
            assert_eq!(
                decode_audio(&blob),
                expected.map_err(str::to_owned),
                "{blob:?}"
            );
        }
        let huge = blob("audio/pcm", &"A".repeat((MAX_AUDIO_PART + 4) / 3 * 4 + 4));
        assert_eq!(
            decode_audio(&huge),
            Err("audio part larger than 8 MiB dropped".to_owned())
        );
    }
}
