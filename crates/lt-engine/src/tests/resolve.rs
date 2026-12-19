//! 7.3: provider resolution, capabilities of other kinds, unknown kinds, voice cache.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use lt_core::api::{ApiError, EventKind, StartRequest, TranscriptKind};
use lt_core::config::Direction;
use lt_core::provider::{Capabilities, SessionEvent, TargetLanguages};

use super::harness::{CONFIG, Harness};
use super::{audio, profile, until};
use lt_testkit::{FakeKind, chunk, full_capabilities};

/// No voice selection and no echo.
fn basic() -> Arc<FakeKind> {
    FakeKind::new(
        "basic",
        Capabilities {
            voice_selection: false,
            echo: false,
            ..full_capabilities()
        },
    )
}

/// Text only.
fn subs() -> Arc<FakeKind> {
    FakeKind::new(
        "subs",
        Capabilities {
            speech_output: false,
            voice_selection: false,
            voice_replication: false,
            echo: false,
            ..full_capabilities()
        },
    )
}

/// Needs the source language.
fn strict() -> Arc<FakeKind> {
    FakeKind::new(
        "strict",
        Capabilities {
            source_auto_detect: false,
            source_selection: true,
            target_languages: TargetLanguages::Any,
            ..full_capabilities()
        },
    )
}

const KINDS: &str = r#"
[providers.b]
kind = "basic"
[providers.s]
kind = "subs"
[providers.x]
kind = "strict"
[providers.n]
kind = "nope"

[keys.kb]
provider = "b"
tier = "paid"
env_var = "PAID"
[keys.ks]
provider = "s"
tier = "paid"
env_var = "PAID"
[keys.kx]
provider = "x"
tier = "paid"
env_var = "PAID"
[keys.kn]
provider = "n"
tier = "paid"
env_var = "PAID"
"#;

fn invalid(result: Result<(), ApiError>) -> String {
    match result {
        Err(ApiError::Invalid(errors)) => errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
        other => panic!("expected a validation error, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn capabilities_limit_profiles_voices_and_sessions() {
    let (b, x) = (basic(), strict());
    let h = Harness::with_kinds(Some(&format!("{CONFIG}{KINDS}")), &[b, subs(), x.clone()]);

    let mut voiced = profile("voiced", "video_in", "kb");
    voiced.directions[0].voice = Some("Kore".into());
    let message = invalid(h.engine.create_profile(voiced).await);
    assert!(message.contains("`voice` is not supported"), "{message}");
    let message = h
        .engine
        .voices("b", "ru", None)
        .await
        .unwrap_err()
        .to_string();
    assert!(message.contains("no voice selection"), "{message}");

    let message = invalid(
        h.engine
            .create_profile(profile("auto", "video_in", "kx"))
            .await,
    );
    assert!(message.contains("requires `source_language`"), "{message}");
    let mut explicit = Direction::new("adhoc", "video_in", "ru", "kx");
    explicit.source_language = Some("en".into());
    h.engine.start(StartRequest::AdHoc(explicit)).await.unwrap();
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    until(|| x.session_count() == 1).await;
    let language = x.with_session(0, |s| s.config.source_language.clone());
    assert_eq!(language.as_deref(), Some("en"));
}

#[tokio::test(flavor = "multi_thread")]
async fn transcript_only_kind_runs_without_output() {
    let s = subs();
    let h = Harness::with_kinds(
        Some(&format!("{CONFIG}{KINDS}")),
        &[basic(), s.clone(), strict()],
    );
    let mut events = h.engine.subscribe();
    h.engine
        .start(StartRequest::AdHoc(Direction::new(
            "adhoc", "video_in", "ru", "ks",
        )))
        .await
        .unwrap();
    assert_eq!(h.outputs.count(), 0);
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    until(|| s.session_count() == 1).await;
    s.with_session(0, |s| {
        s.emit(SessionEvent::Said("привет".into()));
        s.emit(audio(1, 0.1));
        s.emit(SessionEvent::TurnComplete);
    });
    super::wait_for(&mut events, |k| {
        matches!(k, EventKind::Transcript { kind: TranscriptKind::Said, text, .. } if text == "привет")
    })
    .await;
    super::wait_for(&mut events, |k| matches!(k, EventKind::TurnEnd { .. })).await;
    let end = h.engine.stop().await.unwrap();
    assert!(end.usage[0].usage.received > 0.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_kind_is_reported_and_only_its_profiles_refuse_to_start() {
    let config = format!(
        "{CONFIG}{KINDS}\n[[profiles]]\nname = \"lost\"\n[[profiles.directions]]\nid = \"d\"\ninput = \"video_in\"\ntarget_language = \"ru\"\nkey = \"kn\"\n"
    );
    let h = Harness::with_kinds(Some(&config), &[basic(), subs(), strict()]);
    let providers = h.engine.providers().await.unwrap();
    let lost = providers.iter().find(|p| p.id == "n").unwrap();
    assert_eq!(
        lost.details.as_ref().unwrap_err(),
        "unknown provider kind `nope`"
    );
    assert!(
        providers
            .iter()
            .filter(|p| p.id != "n")
            .all(|p| p.details.is_ok())
    );

    let message = h
        .engine
        .start(StartRequest::Profile("lost".into()))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("unknown provider kind `nope`"),
        "{message}"
    );
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn voice_lists_are_cached_per_provider_config_and_language() {
    let config = format!("{CONFIG}{KINDS}");
    let h = Harness::with_kinds(Some(&config), &[basic(), subs(), strict()]);
    let calls = || h.kind.voice_calls.load(Ordering::SeqCst);
    h.engine.voices("p", "ru", None).await.unwrap();
    h.engine.voices("p", "ru", Some("free")).await.unwrap();
    assert_eq!(calls(), 1);
    h.engine.voices("p", "de", None).await.unwrap();
    assert_eq!(calls(), 2);

    let edited = h.config_text().unwrap().replacen(
        "kind = \"fake\"",
        "kind = \"fake\"\nmodel = \"other\"",
        1,
    );
    std::fs::write(&h.paths.config, edited).unwrap();
    h.engine.voices("p", "ru", None).await.unwrap();
    assert_eq!(calls(), 3);

    // Offline with nothing cached for the language.
    h.kind.voices_fail.store(true, Ordering::SeqCst);
    let message = h
        .engine
        .voices("p", "fr", None)
        .await
        .unwrap_err()
        .to_string();
    assert!(message.contains("offline"), "{message}");
    h.engine.voices("p", "ru", None).await.unwrap();
    assert_eq!(calls(), 4);

    let message = h
        .engine
        .voices("p", "ru", Some("kb"))
        .await
        .unwrap_err()
        .to_string();
    assert!(message.contains("belongs to provider `b`"), "{message}");
}

#[tokio::test]
async fn m20_catalog_cache_respects_key_usability_and_provider_revisions() {
    use lt_core::api::Draft;
    use lt_core::provider::ProviderErrorKind;
    use std::time::Duration;

    let missing = Harness::new(Some(CONFIG));
    missing.engine.voices("p", "ru", None).await.unwrap();
    lt_testkit::lock(&missing.secrets.env).clear();
    let missing_rejected = missing.engine.voices("p", "ru", None).await.is_err();

    let mut stale_rejected = Vec::new();
    for kind in [
        ProviderErrorKind::InvalidKey,
        ProviderErrorKind::PermissionDenied,
    ] {
        let h = Harness::new(Some(CONFIG));
        h.engine.voices("p", "ru", None).await.unwrap();
        for (at, _) in lt_testkit::lock(&h.engine.ctx.voices).values_mut() {
            *at -= Duration::from_hours(25);
        }
        *lt_testkit::lock(&h.kind.voices_error) =
            Some(lt_core::provider::ProviderError::new(kind, "key rejected"));
        stale_rejected.push(h.engine.voices("p", "ru", None).await.is_err());
    }

    let edited = Harness::new(Some(CONFIG));
    edited.engine.voices("p", "ru", None).await.unwrap();
    let draft = edited.engine.export_draft().await.unwrap();
    let original = draft.text.clone();
    let text = draft
        .text
        .replace("kind = \"fake\"", "kind = \"fake\"\nmodel = \"other\"");
    edited
        .engine
        .apply_draft(Draft { text, ..draft })
        .await
        .unwrap();
    edited.engine.voices("p", "ru", None).await.unwrap();
    let draft = edited.engine.export_draft().await.unwrap();
    edited
        .engine
        .apply_draft(Draft {
            text: original,
            ..draft
        })
        .await
        .unwrap();
    edited.engine.voices("p", "ru", None).await.unwrap();

    assert_eq!(
        (
            missing_rejected,
            stale_rejected,
            edited.kind.voice_calls.load(Ordering::SeqCst)
        ),
        (true, vec![true, true], 3),
        "expected rejection with no usable key, rejection after a permanent error, and a fresh fetch after reversion"
    );
}

#[tokio::test]
async fn r20_in_flight_voice_lookup_cannot_restore_an_invalidated_model_cache() {
    use lt_core::api::Draft;

    let h = Harness::new(Some(CONFIG));
    let (fetching, release) = h.kind.gate_voices();
    let engine = h.engine.clone();
    let old_fetch = tokio::spawn(async move { engine.voices("p", "ru", None).await });
    fetching.await.unwrap();

    let draft = h.engine.export_draft().await.unwrap();
    let original = draft.text.clone();
    let text = original.replace("kind = \"fake\"", "kind = \"fake\"\nmodel = \"different\"");
    h.engine.apply_draft(Draft { text, ..draft }).await.unwrap();
    release.send(()).unwrap();
    let _ = old_fetch.await.unwrap();

    let draft = h.engine.export_draft().await.unwrap();
    h.engine
        .apply_draft(Draft {
            text: original,
            ..draft
        })
        .await
        .unwrap();
    h.engine.voices("p", "ru", None).await.unwrap();
    assert_eq!(
        h.kind.voice_calls.load(Ordering::SeqCst),
        2,
        "restoring the original model must fetch voices again"
    );
}

#[tokio::test]
async fn r20_voice_quota_error_is_reported_even_with_a_stale_list() {
    use lt_core::provider::{ProviderError, ProviderErrorKind};

    let h = Harness::new(Some(CONFIG));
    h.engine.voices("p", "ru", None).await.unwrap();
    for (at, _) in lt_testkit::lock(&h.engine.ctx.voices).values_mut() {
        *at -= std::time::Duration::from_hours(25);
    }
    *lt_testkit::lock(&h.kind.voices_error) = Some(ProviderError::new(
        ProviderErrorKind::Quota,
        "provider voice quota exceeded",
    ));

    let result = h.engine.voices("p", "ru", None).await;
    assert_eq!(h.kind.voice_calls.load(Ordering::SeqCst), 2);
    assert!(
        matches!(&result, Err(error) if error.to_string().contains("provider voice quota exceeded")),
        "expected the provider quota error, got {result:?}"
    );
}
