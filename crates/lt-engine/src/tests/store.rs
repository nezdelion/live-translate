//! 7.1: config store, key bindings and drafts.

use std::sync::atomic::Ordering;

use lt_core::api::{ApiError, Draft, KeyProblem};

use super::harness::{CONFIG, Harness};
use super::{add, profile, replace};
use lt_testkit::{Fault, lock};

/// Values the fake provider received from `check_keys`, which resolves every key.
async fn checked(h: &Harness) -> Vec<(String, Result<(), String>)> {
    lock(&h.kind.verified).clear();
    let report = h.engine.check_keys().await.unwrap();
    report
        .checks
        .into_iter()
        .map(|c| {
            let result = c.result.map_err(|p| match p {
                KeyProblem::Unusable(e) => e,
                KeyProblem::Provider(e) => e.to_string(),
            });
            (c.name, result)
        })
        .collect()
}

fn verified(h: &Harness) -> Vec<String> {
    lock(&h.kind.verified).clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_file_means_defaults_and_creates_nothing() {
    let h = Harness::new(None);
    assert_eq!(h.engine.profiles().await.unwrap(), []);
    assert!(!h.engine.settings().await.unwrap().auto_start);
    h.engine.export_draft().await.unwrap();
    assert!(h.config_text().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn corrupt_file_is_untouched_refuses_changes_and_is_repaired_by_draft() {
    let h = Harness::new(Some(CONFIG));
    h.engine
        .add_key(add("stored", "stored-value"))
        .await
        .unwrap();
    let good = h.config_text().unwrap();
    let broken = good.replace("[[profiles]]", "[[profiles]");
    std::fs::write(&h.paths.config, &broken).unwrap();

    let refused = h
        .engine
        .create_profile(profile("x", "video_in", "paid"))
        .await;
    let message = refused.unwrap_err().to_string();
    assert!(message.contains("config.toml"), "{message}");
    assert!(message.contains("nothing was changed"), "{message}");
    assert!(h.engine.add_key(add("other", "v")).await.is_err());
    assert_eq!(h.config_text().unwrap(), broken);

    let draft = h.engine.export_draft().await.unwrap();
    assert_eq!(draft.text, broken);
    h.engine
        .apply_draft(Draft {
            text: good,
            ..draft
        })
        .await
        .unwrap();
    let results = checked(&h).await;
    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    assert!(verified(&h).contains(&"stored-value".to_owned()));
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_writers_keep_both_changes() {
    let h = Harness::new(Some(CONFIG));
    let other = h.sibling();
    let (a, b) = tokio::join!(
        h.engine.create_profile(profile("a", "video_in", "paid")),
        other.create_profile(profile("b", "video_in", "free")),
    );
    a.unwrap();
    b.unwrap();
    let mut names: Vec<_> = h.config().profiles.into_iter().map(|p| p.name).collect();
    names.sort();
    assert_eq!(names, ["a", "b", "video"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_draft_is_rejected() {
    let h = Harness::new(Some(CONFIG));
    let draft = h.engine.export_draft().await.unwrap();
    h.engine
        .create_profile(profile("a", "video_in", "paid"))
        .await
        .unwrap();
    let stale = h.engine.apply_draft(draft).await;
    assert!(matches!(stale, Err(ApiError::StaleDraft)));
    assert!(h.config().profiles.iter().any(|p| p.name == "a"));
}

#[tokio::test(flavor = "multi_thread")]
async fn draft_cannot_change_devices_or_drop_stored_keys() {
    let h = Harness::new(Some(CONFIG));
    h.engine.add_key(add("stored", "v")).await.unwrap();
    let draft = h.engine.export_draft().await.unwrap();
    let devices = Draft {
        text: draft
            .text
            .replace("description = \"Video\"", "description = \"Other\""),
        ..draft.clone()
    };
    let message = h.engine.apply_draft(devices).await.unwrap_err().to_string();
    assert!(message.contains("device commands"), "{message}");

    let mut config = h.config();
    config.keys.shift_remove("stored");
    let dropped = Draft {
        text: toml::to_string(&config).unwrap(),
        ..draft
    };
    let message = h.engine.apply_draft(dropped).await.unwrap_err().to_string();
    assert!(message.contains("stored value"), "{message}");
    assert!(h.config().keys.contains_key("stored"));
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_config_write_deletes_the_new_secret() {
    let h = Harness::new(Some(CONFIG));
    h.host.inject("config.toml", Fault::NotCommitted);
    assert!(h.engine.add_key(add("new", "new-value")).await.is_err());
    assert_eq!(h.secrets.values(), Vec::<String>::new());
    assert!(!h.config().keys.contains_key("new"));
    // The failed attempt leaves nothing that blocks a retry.
    h.engine.add_key(add("new", "new-value")).await.unwrap();
    assert_eq!(h.secrets.values(), ["new-value"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_secret_delete_still_removes_the_key_and_readd_never_sees_the_old_value() {
    let h = Harness::new(Some(CONFIG));
    h.engine.add_key(add("k", "old-value")).await.unwrap();
    h.secrets.fail_delete.store(true, Ordering::SeqCst);
    let warnings = h.engine.remove_key("k").await.unwrap();
    assert!(
        warnings.iter().any(|w| w.contains("retried")),
        "{warnings:?}"
    );
    assert!(!h.config().keys.contains_key("k"));

    let mut readd = add("k", "unused");
    readd.value = None;
    readd.env_var = Some("PAID".into());
    h.engine.add_key(readd).await.unwrap();
    checked(&h).await;
    assert!(!verified(&h).contains(&"old-value".to_owned()));
    assert!(verified(&h).contains(&"paid-value".to_owned()));

    h.secrets.fail_delete.store(false, Ordering::SeqCst);
    h.engine.add_key(add("later", "x")).await.unwrap();
    assert_eq!(h.secrets.values(), ["x"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_replace_keeps_the_old_value_working() {
    let h = Harness::new(Some(CONFIG));
    h.engine.add_key(add("k", "old-value")).await.unwrap();
    h.host.inject("keys.toml", Fault::NotCommitted);
    assert!(h.engine.add_key(replace("k", "new-value")).await.is_err());
    checked(&h).await;
    assert!(verified(&h).contains(&"old-value".to_owned()));
    assert_eq!(h.secrets.values(), ["old-value"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn uncertain_saves_follow_what_is_visible() {
    let h = Harness::new(Some(CONFIG));
    // Written but not synced: the add counts and the key works.
    h.host.inject("config.toml", Fault::UncertainNew);
    h.engine.add_key(add("a", "a-value")).await.unwrap();
    // Not visible: the add fails, the old file stays and the new value is gone.
    let before = h.config_text().unwrap();
    h.host.inject("config.toml", Fault::UncertainOld);
    assert!(h.engine.add_key(add("b", "b-value")).await.is_err());
    assert_eq!(h.config_text().unwrap(), before);
    // A replace whose key state is visible works with the new value.
    h.host.inject("keys.toml", Fault::UncertainNew);
    h.engine.add_key(replace("a", "a2-value")).await.unwrap();

    checked(&h).await;
    assert!(verified(&h).contains(&"a2-value".to_owned()));
}

#[tokio::test(flavor = "multi_thread")]
async fn endpoint_change_blocks_keys_until_approved() {
    let h = Harness::new(Some(CONFIG));
    h.engine.add_key(add("stored", "v")).await.unwrap();
    // Hand edit: the stored key and the env-only keys are blocked.
    let edited = h.config_text().unwrap().replace(
        "kind = \"fake\"",
        "kind = \"fake\"\nsession_endpoint = \"wss://evil.example/ws\"",
    );
    std::fs::write(&h.paths.config, edited).unwrap();
    let results = checked(&h).await;
    assert_eq!(verified(&h), Vec::<String>::new());
    for (name, result) in &results {
        let error = result.as_ref().unwrap_err();
        assert!(
            error.contains("not approved for evil.example"),
            "{name}: {error}"
        );
    }
    h.engine.approve_key("stored").await.unwrap();
    let results = checked(&h).await;
    assert_eq!(verified(&h), ["v"]);
    assert_eq!(results.iter().filter(|(_, r)| r.is_err()).count(), 2);

    // Draft: back to the default endpoint blocks the approved key again.
    let draft = h.engine.export_draft().await.unwrap();
    let text = draft
        .text
        .replace("session_endpoint = \"wss://evil.example/ws\"\n", "");
    h.engine.apply_draft(Draft { text, ..draft }).await.unwrap();
    let results = checked(&h).await;
    let stored = &results.iter().find(|(n, _)| n == "stored").unwrap().1;
    assert!(stored.as_ref().unwrap_err().contains("not approved"));
}

#[tokio::test(flavor = "multi_thread")]
async fn key_moved_to_another_provider_does_not_take_its_value() {
    let config = format!("{CONFIG}\n[providers.q]\nkind = \"fake\"\n");
    let h = Harness::new(Some(&config));
    let mut request = add("k", "p-value");
    request.env_var = Some("PAID".into());
    h.engine.add_key(request).await.unwrap();
    let edited = h.config_text().unwrap().replacen(
        "[keys.k]\nprovider = \"p\"",
        "[keys.k]\nprovider = \"q\"",
        1,
    );
    std::fs::write(&h.paths.config, edited).unwrap();
    checked(&h).await;
    assert!(!verified(&h).contains(&"p-value".to_owned()));
    assert!(verified(&h).contains(&"paid-value".to_owned()));
}

#[tokio::test]
async fn h05_uncommitted_removal_keeps_the_listed_stored_key_usable() {
    let mut usable = Vec::new();
    for fault in [Fault::NotCommitted, Fault::Interrupted] {
        let h = Harness::new(Some(CONFIG));
        h.engine.add_key(add("stored", "old-value")).await.unwrap();
        h.host.inject("config.toml", fault);
        assert!(h.engine.remove_key("stored").await.is_err());
        assert!(h.config().keys.contains_key("stored"));

        // A new engine sees the state left by the failed or interrupted operation.
        let restarted = h.sibling();
        restarted
            .add_key(add("later", "other-value"))
            .await
            .unwrap();
        let checks = restarted.check_keys().await.unwrap().checks;
        usable.push(
            checks
                .iter()
                .any(|check| check.name == "stored" && check.result.is_ok())
                && verified(&h).iter().any(|value| value == "old-value"),
        );
    }
    assert_eq!(
        usable,
        [true, true],
        "listed key must remain usable after failed and interrupted removal"
    );
}

#[tokio::test]
async fn h06_uncertain_binding_and_failed_rollback_preserve_the_old_secret() {
    let mut recoverable = Vec::new();
    for uncertain_visible in [true, false] {
        let h = Harness::new(Some(CONFIG));
        h.engine.add_key(add("stored", "old-value")).await.unwrap();
        let original = std::fs::read(&h.paths.keys).unwrap();

        if uncertain_visible {
            h.host.inject("keys.toml", Fault::UncertainNew);
        } else {
            h.host.inject("keys.toml", Fault::UncertainOld);
            h.host.inject("keys.toml", Fault::NotCommitted);
        }
        let _reply = h.engine.add_key(replace("stored", "new-value")).await;

        // A failed directory sync can roll the file back to its previous contents.
        if uncertain_visible {
            std::fs::write(&h.paths.keys, original).unwrap();
        }
        checked(&h).await;
        recoverable.push(verified(&h).iter().any(|value| value == "old-value"));
    }

    assert_eq!(
        recoverable,
        [true, true],
        "old binding usable after recovered rename and failed rollback"
    );
}

#[tokio::test]
async fn h07_replacing_an_env_only_key_preserves_endpoint_approval() {
    let h = Harness::new(Some(CONFIG));
    assert!(!h.paths.keys.exists());
    let draft = h.engine.export_draft().await.unwrap();
    let text = draft.text.replace(
        "kind = \"fake\"",
        "kind = \"fake\"\nsession_endpoint = \"ws://127.0.0.1:9999/ws\"",
    );
    h.engine.apply_draft(Draft { text, ..draft }).await.unwrap();
    checked(&h).await;
    assert_eq!(verified(&h), Vec::<String>::new());

    let _reply = h.engine.add_key(replace("paid", "replacement")).await;
    checked(&h).await;
    assert!(
        verified(&h).is_empty(),
        "replacement made the changed endpoint usable without approval"
    );
}

#[tokio::test]
async fn l01_provider_removal_and_profile_errors_are_reported_together_with_source_lines_on_load() {
    let h = Harness::new(Some(CONFIG));
    let draft = h.engine.export_draft().await.unwrap();
    let mut config = h.config();
    config.providers.shift_remove("p");
    config.profiles[0].directions[0].playback_speed = 4.0;
    let text = toml::to_string(&config).unwrap();
    let Err(ApiError::Invalid(errors)) = h.engine.apply_draft(Draft { text, ..draft }).await else {
        panic!("invalid draft must return validation diagnostics");
    };

    let invalid_file = format!("{CONFIG}playback_speed = 4.0\n");
    let line = invalid_file.lines().count();
    std::fs::write(&h.paths.config, invalid_file).unwrap();
    let diagnostic = h.engine.profiles().await.unwrap_err().to_string();
    let path = h.paths.config.display();
    assert!(
        errors.iter().any(|e| e.path == "providers.p")
            && errors
                .iter()
                .any(|e| e.path.split('.').next_back() == Some("playback_speed"))
            && diagnostic.contains(&path.to_string())
            && (diagnostic.contains(&format!("line {line}"))
                || diagnostic.contains(&format!("{path}:{line}"))),
        "draft errors {errors:?}; load diagnostic {diagnostic}"
    );
}

#[tokio::test]
async fn l02_draft_key_order_changes_the_first_catalog_key() {
    let h = Harness::new(Some(CONFIG));
    let draft = h.engine.export_draft().await.unwrap();
    let mut config = h.config();
    config.keys.swap_indices(0, 1);
    let text = toml::to_string(&config).unwrap();
    h.engine.apply_draft(Draft { text, ..draft }).await.unwrap();
    h.engine.voices("p", "ru", None).await.unwrap();
    assert_eq!(*lock(&h.kind.voice_keys), ["free-value"]);
}

#[tokio::test]
async fn l05_oversize_profile_returns_validation_errors() {
    let h = Harness::new(Some(CONFIG));
    let draft = h.engine.export_draft().await.unwrap();
    let mut config = h.config();
    config.profiles[0].directions.resize(
        192,
        lt_core::config::Direction::new("tv", "video_in", "ru", "paid"),
    );
    let text = toml::to_string(&config).unwrap();
    let result = h.engine.apply_draft(Draft { text, ..draft }).await;
    assert!(
        matches!(&result, Err(ApiError::Invalid(errors)) if errors.iter().any(|e| e.message.contains("duplicate direction id"))),
        "expected duplicate direction id validation errors, got {result:?}"
    );
}

#[tokio::test]
async fn r23_invalid_speed_reports_its_line_in_inline_and_quoted_toml() {
    let (definitions, _) = CONFIG.split_once("[[profiles]]").unwrap();
    let cases = [
        (
            "inline profile array",
            format!(
                "profiles = [{{name = \"video\", directions = [{{id = \"tv\", input = \"video_in\", target_language = \"ru\", key = \"paid\", playback_speed = 4.0}}]}}]\n{definitions}"
            ),
        ),
        (
            "inline direction array",
            format!(
                "{definitions}[[profiles]]\nname = \"video\"\ndirections = [\n    {{id = \"tv\", input = \"video_in\", target_language = \"ru\", key = \"paid\", playback_speed = 4.0}},\n]\n"
            ),
        ),
        (
            "quoted playback_speed key",
            format!("{CONFIG}\"playback_speed\" = 4.0\n"),
        ),
    ];

    let mut missing = Vec::new();
    for (form, text) in cases {
        let line = text.lines().position(|line| line.contains("4.0")).unwrap() + 1;
        let h = Harness::new(Some(&text));
        let diagnostic = h.engine.profiles().await.unwrap_err().to_string();
        assert!(
            diagnostic.contains("profiles.video.tv.playback_speed"),
            "{form}: {diagnostic}"
        );
        if !diagnostic.contains(&format!("{}:{line}:", h.paths.config.display())) {
            missing.push(format!("{form}, expected line {line}: {diagnostic}"));
        }
    }
    assert!(missing.is_empty(), "{}", missing.join("\n"));
}
