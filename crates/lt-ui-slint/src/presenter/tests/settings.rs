//! Keys, start behavior, the restore at start and notifications.

use lt_engine::Credential;
use lt_testkit::FakeLoopback;

use super::*;
use lt_engine::api::PassthroughLink;

fn replace(name: &str, value: &str) -> Command {
    Command::Key(KeyCommand::Replace {
        name: name.into(),
        value: Credential::new(value),
    })
}

fn checked(view: &View, key: &str) -> Option<KeyVerdict> {
    match view.key_results.get(key)? {
        KeyResult::Checked(check) => Some(check.verdict.clone()),
        _ => None,
    }
}

// ---------------------------------------------------------------- keys

#[tokio::test(start_paused = true)]
async fn a_replaced_value_is_stored_and_checked_next_to_its_key() {
    let mut rig = Rig::new(CONFIG).await;
    rig.send(replace("empty", "new-value"));
    let view = rig
        .until(|v| checked(v, "empty").is_some() && !v.keys[2].is_empty())
        .await;
    assert_eq!(checked(&view, "empty"), Some(KeyVerdict::Works));
    assert_eq!(rig.env.secrets.values(), ["new-value"]);
    assert!(!format!("{view:?}").contains("new-value"));

    rig.send(replace("empty", "bad"));
    rig.until(|v| matches!(checked(v, "empty"), Some(KeyVerdict::Rejected(_))))
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_key_can_be_added_and_removed() {
    let config = CONFIG.replace(
        "[providers.p]",
        "[providers.gemini]\nkind = \"fake\"\n[providers.p]",
    );
    let mut rig = Rig::new(&config).await;
    rig.send(Command::Key(KeyCommand::Add {
        name: "second".into(),
        tier: Tier::Free,
        value: Credential::new("value"),
    }));
    let view = rig
        .until(|v| checked(v, "second").is_some() && v.keys.len() == 4)
        .await;
    assert_eq!(view.keys[3].tier, Tier::Free);
    rig.send(Command::Key(KeyCommand::Remove("second".into())));
    let view = rig.until(|v| v.keys.len() == 3).await;
    assert!(!view.key_results.contains_key("second"));
    assert_eq!(rig.env.secrets.values(), [""; 0]);
}

#[tokio::test(start_paused = true)]
async fn a_used_key_is_not_removed_and_its_rows_are_named() {
    let config = CONFIG.replace(
        "target_language = \"de\"\nkey = \"paid\"",
        "target_language = \"de\"\nkey = \"free\"",
    );
    let mut rig = Rig::new(&config).await;
    rig.send(Command::Key(KeyCommand::Remove("free".into())));
    let view = rig.until(|v| v.key_results.contains_key("free")).await;
    let user = |row| KeyUser {
        profile: "main".into(),
        row,
    };
    assert_eq!(
        view.key_results["free"],
        KeyResult::InUse(vec![
            user(Caption::TheyHearMe),
            user(Caption::Named("TV".into()))
        ])
    );
    assert_eq!(rig.engine.keys().await.unwrap().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_key_for_a_changed_endpoint_is_allowed_in_the_settings() {
    let config = CONFIG.replace(
        "kind = \"fake\"\n",
        "kind = \"fake\"\nsession_endpoint = \"wss://proxy.example/ws\"\n",
    );
    let mut rig = Rig::new(&config).await;
    rig.send(Command::Key(KeyCommand::Check("paid".into())));
    rig.until(|v| {
        checked(v, "paid")
            == Some(KeyVerdict::NotApproved(vec![
                "wss://proxy.example/ws".into(),
            ]))
    })
    .await;
    rig.send(Command::Key(KeyCommand::Approve("paid".into())));
    rig.until(|v| checked(v, "paid") == Some(KeyVerdict::Works) && v.keys[0].approved)
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_slow_key_check_leaves_the_other_controls_working() {
    let mut rig = Rig::new(CONFIG).await;
    let (entered, release) = rig.env.kind.gate_verify();
    rig.send(Command::Key(KeyCommand::Check("paid".into())));
    entered.await.unwrap();
    rig.edit("listen", Edit::Language("de".into()));
    let view = rig.until(|v| row(v, "listen").language == "de").await;
    assert_eq!(view.key_results["paid"], KeyResult::Working);
    release.send(()).unwrap();
    rig.until(|v| checked(v, "paid") == Some(KeyVerdict::Works))
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_key_at_work_takes_no_other_command() {
    let mut rig = Rig::new(CONFIG).await;
    let (entered, release) = rig.env.kind.gate_verify();
    rig.send(Command::Key(KeyCommand::Check("empty".into())));
    rig.send(Command::Key(KeyCommand::Check("paid".into())));
    entered.await.unwrap();
    rig.send(replace("paid", "new-value"));
    rig.send(Command::Key(KeyCommand::Check("free".into())));
    rig.until(|v| checked(v, "free").is_some()).await;
    assert_eq!(rig.view.borrow().key_results["paid"], KeyResult::Working);
    release.send(()).unwrap();
    rig.until(|v| checked(v, "paid") == Some(KeyVerdict::Works))
        .await;
    assert_eq!(rig.env.secrets.values(), [""; 0]);
}

#[tokio::test(start_paused = true)]
async fn a_secret_that_stays_after_its_key_is_told() {
    let mut rig = Rig::new(CONFIG).await;
    rig.send(replace("empty", "value"));
    rig.until(|v| checked(v, "empty").is_some()).await;
    rig.env.secrets.fail_delete.store(true, Ordering::SeqCst);
    rig.send(Command::Key(KeyCommand::Remove("empty".into())));
    let view = rig.until(|v| v.keys.len() == 2).await;
    let view = if view.problem.is_some() {
        view
    } else {
        rig.settled().await
    };
    assert!(
        matches!(view.problem, Some(Problem::Leftover(_))),
        "{:?}",
        view.problem
    );
}

// ---------------------------------------------------------------- start behavior

#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn launch_at_login_adds_and_removes_the_autostart_entry() {
    let mut rig = Rig::new(CONFIG).await;
    let settings = rig.settled().await.settings;
    assert!(!settings.launch_at_login && !settings.start_last_profile);
    let entry = rig
        .temp
        .path()
        .join("config/autostart/live-translate.desktop");
    rig.send(Command::LaunchAtLogin(true));
    rig.until(|v| v.settings.launch_at_login).await;
    let text = std::fs::read_to_string(&entry).unwrap();
    assert!(
        text.lines()
            .any(|l| l.starts_with("Exec=") && l.ends_with(" --hidden"))
    );
    rig.send(Command::LaunchAtLogin(false));
    rig.until(|v| !v.settings.launch_at_login).await;
    assert!(!entry.exists());

    std::fs::remove_dir(entry.parent().unwrap()).unwrap();
    std::fs::write(entry.parent().unwrap(), "not a directory").unwrap();
    rig.send(Command::LaunchAtLogin(true));
    let view = rig.until(|v| v.settings.refused.is_some()).await;
    assert!(!view.settings.launch_at_login);
}

#[tokio::test(start_paused = true)]
async fn the_last_profile_starts_with_the_app_only_when_asked_to() {
    let mut rig = Rig::new(CONFIG).await;
    rig.settled().await;
    assert!(rig.engine.status().await.run.is_none());
    rig.send(Command::StartLastProfile(true));
    rig.until(|v| v.settings.start_last_profile).await;

    let config = format!("auto_start = true\n{CONFIG}");
    let mut rig = Rig::open(&config, |_, _| {});
    let view = rig
        .until(|v| {
            v.rows
                .iter()
                .any(|r| r.id == "listen" && r.state == RowState::NothingConnected)
        })
        .await;
    assert_eq!(view.profile.as_deref(), Some("main"));
    let run = rig.engine.status().await.run.unwrap();
    assert_eq!(run.profile.as_deref(), Some("main"));
}

/// The passthrough of the microphone as an interrupted run left it.
fn silent_microphone(env: &Env) {
    let left = FakeLoopback {
        target: "mic".into(),
        volume: 0.0,
        link: PassthroughLink::Linked,
    };
    lock(&env.devices.loopbacks).insert("lt_speak".into(), vec![left]);
}

#[tokio::test(start_paused = true)]
async fn a_microphone_left_silent_is_restored_before_a_profile_starts() {
    let config = format!("auto_start = true\n{CONFIG}");
    let mut rig = Rig::open(&config, |env, _| silent_microphone(env));
    rig.until(|v| {
        v.rows
            .iter()
            .any(|r| r.id == "speak" && r.state == RowState::NothingConnected)
    })
    .await;
    let first = lock(&rig.env.devices.set_volume_calls)[0].clone();
    assert_eq!(first, ("lt_speak".into(), 1.0));
}

#[tokio::test(start_paused = true)]
async fn a_failed_restore_is_a_warning() {
    let mut rig = Rig::open(CONFIG, |env, _| {
        silent_microphone(env);
        env.devices
            .fail_set_volume_once
            .store(true, Ordering::SeqCst);
    });
    let view = rig
        .until(|v| matches!(v.problem, Some(Problem::Restore(_))))
        .await;
    assert_eq!(view.control, Control::Start);
}

// ---------------------------------------------------------------- notifications

fn told(rig: &mut Rig) -> Vec<Notification> {
    std::iter::from_fn(|| rig.notifications.try_recv().ok()).collect()
}

/// `main` runs with the window hidden, and nothing has been told so far.
async fn hidden() -> Rig {
    let mut rig = Rig::running().await;
    rig.send(Command::Visible(false));
    rig.settled().await;
    assert_eq!(told(&mut rig), []);
    rig
}

async fn fail_tv(rig: &mut Rig) {
    rig.env.kind.script(Connect::Fail(fatal()));
    let loud = chunk(1, true);
    rig.env.audio.feed("lt_listen_2").send(loud).unwrap();
    rig.until(|v| row(v, "listen_2").state.needs_attention())
        .await;
}

async fn restart_tv(rig: &mut Rig) {
    rig.edit("listen_2", Edit::Enabled(false));
    rig.edit("listen_2", Edit::Enabled(true));
    rig.until_state("listen_2", RowState::WaitingForSpeech)
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_failed_row_is_told_at_most_once_a_minute() {
    let mut rig = hidden().await;
    let failed = [Notification::RowFailed {
        row: Caption::Named("TV".into()),
        cause: Cause::KeyRejected,
    }];
    fail_tv(&mut rig).await;
    assert_eq!(told(&mut rig), failed);
    restart_tv(&mut rig).await;
    fail_tv(&mut rig).await;
    assert_eq!(told(&mut rig), []);
    time::sleep(Duration::from_secs(60)).await;
    restart_tv(&mut rig).await;
    fail_tv(&mut rig).await;
    assert_eq!(told(&mut rig), failed);
}

#[tokio::test(start_paused = true)]
async fn nothing_is_told_while_the_window_is_visible() {
    let mut rig = Rig::running().await;
    fail_tv(&mut rig).await;
    rig.send(Command::Visible(false));
    rig.settled().await;
    assert_eq!(told(&mut rig), []);
}

#[tokio::test(start_paused = true)]
async fn an_untranslated_voice_is_told_once_with_the_application() {
    let mut rig = hidden().await;
    rig.speak_unanswered("mic").await;
    rig.until(|v| !v.untranslated_voice.is_empty()).await;
    time::sleep(Duration::from_secs(10)).await;
    let zoom = Notification::UntranslatedVoice(vec!["Zoom".into()]);
    assert_eq!(told(&mut rig), [zoom]);
}

#[tokio::test(start_paused = true)]
async fn a_lost_audio_server_is_told() {
    let mut rig = hidden().await;
    let fail = &rig.env.devices.fail_observe;
    fail.store(true, Ordering::SeqCst);
    rig.until(|v| matches!(v.problem, Some(Problem::Audio(_))))
        .await;
    assert_eq!(told(&mut rig), [Notification::AudioLost]);
}

#[tokio::test(start_paused = true)]
async fn a_start_refused_with_the_window_hidden_is_told() {
    let mut rig = Rig::new(CONFIG).await;
    let _lease = run_elsewhere(&rig);
    rig.send(Command::Start);
    rig.until(|v| matches!(v.problem, Some(Problem::Start(_))))
        .await;
    let told = told(&mut rig);
    assert!(
        matches!(
            told[..],
            [Notification::StartFailed(ApiError::RunElsewhere(_))]
        ),
        "{told:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn only_changed_addresses_are_told_before_a_key_is_pasted() {
    let rig = Rig::new(CONFIG).await;
    assert!(rig.view.borrow().changed_addresses.is_empty());
    let config = CONFIG.replace(
        "kind = \"fake\"\n",
        "kind = \"fake\"\nsession_endpoint = \"wss://proxy.example/ws\"\n",
    );
    let rig = Rig::new(&config).await;
    let told = rig.view.borrow().changed_addresses.clone();
    let addresses = vec!["wss://proxy.example/ws".to_owned()];
    assert_eq!(told, [("p".to_owned(), addresses)].into());
}
