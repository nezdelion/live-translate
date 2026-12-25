//! Adding and removing rows and profiles.

use super::*;

/// `main` without the TV: its row and its device.
fn call_config() -> String {
    let device =
        "[[devices]]\nid = \"lt_listen_2\"\nkind = \"speaker\"\ndescription = \"LT · TV\"\n";
    let row = "[[profiles.directions]]\nid = \"listen_2\"\n";
    assert!(CONFIG.contains(device) && CONFIG.contains(row));
    let config = CONFIG.replace(device, "");
    config[..config.find(row).unwrap()].to_owned()
}

fn application(name: &str, output: Option<&str>) -> Command {
    Command::Add {
        new: NewRow::Application {
            name: name.into(),
            output: output.map(str::to_owned),
        },
        language: "de".into(),
    }
}

/// Directions whose state changed since `events` was read last.
fn touched(events: &mut Subscription) -> Vec<String> {
    let mut touched = Vec::new();
    while let Some(Some(Delivery::Event(event))) = events.recv().now_or_never() {
        if let EventKind::State { direction, .. } = event.kind {
            touched.push(direction);
        }
    }
    touched.dedup();
    touched
}

async fn running_call() -> Rig {
    let mut rig = Rig::new(&call_config()).await;
    rig.connect("lt_listen", &["Zoom"]);
    rig.connect("lt_speak", &["Zoom"]);
    rig.send(Command::Visible(true));
    rig.send(Command::Start);
    rig.until(|v| v.rows.iter().all(|r| r.state == RowState::WaitingForSpeech))
        .await;
    rig
}

#[tokio::test(start_paused = true)]
async fn a_tv_added_during_a_call_runs_without_interrupting_it() {
    let mut rig = running_call().await;
    let options = rig.view.borrow().new_row.clone();
    assert_eq!((options.my_voice, options.tier), (false, Some(Tier::Paid)));

    let mut events = rig.engine.subscribe();
    rig.connect("lt_listen_2", &["Kodi"]);
    rig.send(application("TV", Some("headphones")));
    let view = rig
        .until(|v| {
            // The new device is read after the new row.
            matches!(v.addition, Addition::Added(_))
                && row(v, "listen_2").lt_device.is_some()
                && row(v, "listen_2").state == RowState::WaitingForSpeech
        })
        .await;
    let device = LtDevice {
        description: "LT · TV".into(),
        kind: DeviceKind::Speaker,
    };
    assert_eq!(view.addition, Addition::Added(device));
    let tv = row(&view, "listen_2");
    assert_eq!(tv.caption, Caption::Named("TV".into()));
    assert_eq!((tv.language.as_str(), tv.key.as_str()), ("de", "paid"));
    assert_eq!(tv.to.as_deref(), Some("headphones"));
    assert_eq!(rig.passthrough_target("lt_listen_2"), "headphones");
    let persisted = lock(&rig.env.devices.persisted).clone().unwrap();
    assert!(persisted.contains(&"lt_listen_2".to_owned()));
    assert_eq!(touched(&mut events), ["listen_2"]);
}

#[tokio::test(start_paused = true)]
async fn a_new_speaker_takes_the_first_number_free_everywhere() {
    let mut rig = Rig::new(CONFIG).await;
    rig.send(Command::Pick("home".into()));
    // `lt_listen_2` belongs to `main`.
    rig.send(application("Radio", None));
    let view = rig.until(|v| v.rows.len() == 2).await;
    assert_eq!(view.rows[1].id, "listen_3");
    assert_eq!(rig.devices().await.last().unwrap(), "lt_listen_3");
    // The system output has no LT device, so the original can go there.
    assert_eq!(rig.passthrough_target("lt_listen_3"), "speakers");
}

#[tokio::test(start_paused = true)]
async fn a_row_that_cannot_be_saved_leaves_no_device() {
    let mut rig = Rig::new(&call_config()).await;
    rig.send(Command::Add {
        new: NewRow::Application {
            name: "TV".into(),
            output: None,
        },
        language: String::new(),
    });
    let view = rig
        .until(|v| matches!(v.addition, Addition::Refused(ApiError::Invalid(_))))
        .await;
    assert_eq!(view.rows.len(), 2);
    assert_eq!(rig.devices().await, ["lt_listen", "lt_speak"]);
    assert_eq!(*lock(&rig.env.devices.loopbacks_made), ["lt_listen_2"]);
    assert!(!rig.env.devices.names().contains(&"lt_listen_2".into()));
}

#[tokio::test(start_paused = true)]
async fn my_voice_is_offered_until_the_profile_translates_it() {
    let mut rig = Rig::running().await;
    rig.send(Command::Stop);
    rig.send(Command::Pick("home".into()));
    rig.until(|v| v.profile.as_deref() == Some("home") && v.new_row.my_voice)
        .await;
    rig.send(Command::Add {
        new: NewRow::MyVoice {
            microphone: "mic2".into(),
        },
        language: "en".into(),
    });
    let view = rig
        .until(|v| matches!(v.addition, Addition::Added(_)))
        .await;
    assert!(!view.new_row.my_voice);
    let speak = row(&view, "speak");
    assert_eq!(
        (&speak.caption, speak.from.as_deref()),
        (&Caption::TheyHearMe, Some("mic2"))
    );
    // The device is shared, its original follows the microphone of the row.
    assert_eq!(rig.devices().await.len(), 3);
    assert_eq!(rig.passthrough_target("lt_speak"), "mic2");
}

#[tokio::test(start_paused = true)]
async fn my_voice_gets_its_device_when_there_is_none() {
    let start = CONFIG.find("[[devices]]\nid = \"lt_speak\"").unwrap();
    let end = CONFIG.find("[[devices]]\nid = \"lt_listen_2\"").unwrap();
    let mut config = format!("{}{}", &CONFIG[..start], &CONFIG[end..]);
    config.truncate(config.find("[[profiles]]\nname = \"main\"").unwrap());
    let mut rig = Rig::new(&config).await;
    rig.send(Command::Add {
        new: NewRow::MyVoice {
            microphone: "mic".into(),
        },
        language: "en".into(),
    });
    let view = rig
        .until(|v| matches!(v.addition, Addition::Added(_)))
        .await;
    let device = LtDevice {
        description: "LT · Translated mic".into(),
        kind: DeviceKind::Mic,
    };
    assert_eq!(view.addition, Addition::Added(device));
    assert_eq!(rig.passthrough_target("lt_speak"), "mic");
}

#[tokio::test(start_paused = true)]
async fn a_removed_tv_takes_its_speaker_along_during_the_run() {
    let mut rig = Rig::running().await;
    rig.speak("lt_listen_2").await;
    let mut events = rig.engine.subscribe();
    let row = "listen_2".to_owned();
    rig.send(Command::Remove { row });
    rig.until(|v| v.rows.len() == 2).await;
    let view = rig.settled().await;
    assert_eq!(view.problem, None);
    assert_eq!(rig.devices().await, ["lt_listen", "lt_speak"]);
    assert!(!rig.env.devices.names().contains(&"lt_listen_2".into()));
    assert_eq!(touched(&mut events), ["listen_2"]);
    assert!(rig.engine.status().await.run.is_some());
}

#[tokio::test(start_paused = true)]
async fn the_devices_messengers_remember_stay() {
    let mut rig = Rig::new(CONFIG).await;
    rig.send(Command::DeleteProfile("home".into()));
    for row in ["listen", "speak"] {
        rig.send(Command::Remove { row: row.into() });
    }
    rig.until(|v| v.rows.len() == 1 && v.profiles == ["main"])
        .await;
    assert_eq!(rig.devices().await.len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_speaker_of_another_profile_stays() {
    let config = CONFIG.replacen("input = \"lt_listen\"", "input = \"lt_listen_2\"", 1);
    let mut rig = Rig::new(&config).await;
    rig.send(Command::Remove {
        row: "listen_2".into(),
    });
    let view = rig.until(|v| v.rows.len() == 2).await;
    assert_eq!(view.problem, None, "its removal is not even tried");
    assert_eq!(rig.devices().await.len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_speaker_that_cannot_be_removed_is_told() {
    let mut rig = Rig::new(CONFIG).await;
    let fail = &rig.env.devices.fail_persistence;
    fail.store(true, Ordering::SeqCst);
    rig.send(Command::Remove {
        row: "listen_2".into(),
    });
    let view = rig
        .until(|v| matches!(v.problem, Some(Problem::Leftover(_))))
        .await;
    assert_eq!(view.rows.len(), 2);
    rig.send(Command::ProblemSeen);
    rig.until(|v| v.problem.is_none()).await;
}

#[tokio::test(start_paused = true)]
async fn a_refused_removal_keeps_the_row_and_the_profile() {
    let mut rig = Rig::new(CONFIG).await;
    let _lease = run_elsewhere(&rig);
    rig.send(Command::Remove {
        row: "listen_2".into(),
    });
    rig.send(Command::DeleteProfile("main".into()));
    let view = rig.until(|v| v.settings.not_deleted.is_some()).await;
    let tv = row(&view, "listen_2");
    assert!(matches!(tv.refused, Some(ApiError::RunElsewhere(_))));
    assert!(!tv.saving);
    assert_eq!(view.settings.deleting, None);
    let (profile, why) = view.settings.not_deleted.unwrap();
    assert_eq!(profile, "main");
    assert!(matches!(why, ApiError::RunElsewhere(_)));
    assert_eq!(rig.devices().await.len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_deleted_profile_is_stopped_and_takes_its_speakers_along() {
    let mut rig = Rig::running().await;
    rig.send(Command::DeleteProfile("main".into()));
    let view = rig
        .until(|v| v.profiles == ["home"] && v.settings.deleting.is_none())
        .await;
    assert_eq!(view.profile.as_deref(), Some("home"));
    assert_eq!((view.control, view.problem), (Control::Start, None));
    assert!(rig.engine.status().await.run.is_none());
    assert_eq!(rig.devices().await, ["lt_listen", "lt_speak"]);
    assert_eq!(view.wizard, None);
}

#[tokio::test(start_paused = true)]
async fn deleting_the_last_profile_opens_the_wizard_and_keeps_the_keys() {
    let mut rig = Rig::new(CONFIG).await;
    rig.send(Command::DeleteProfile("home".into()));
    rig.send(Command::DeleteProfile("main".into()));
    let view = rig.until(|v| v.wizard.is_some()).await;
    assert_eq!(view.wizard.unwrap().step, Step::Key);
    assert_eq!(view.profile, None);
    assert_eq!(view.keys.len(), 3);
}

#[tokio::test(start_paused = true)]
async fn one_speaker_that_stays_does_not_keep_the_others() {
    let config = format!(
        "{CONFIG}
[[profiles.directions]]
id = \"listen_3\"
input = \"lt_listen_3\"
target_language = \"de\"
key = \"paid\"

[[devices]]
id = \"lt_listen_3\"
kind = \"speaker\"
description = \"LT · Radio\"
"
    );
    let mut rig = Rig::new(&config).await;
    *lock(&rig.env.devices.fail_remove) = Some("lt_listen_2".into());
    rig.send(Command::DeleteProfile("main".into()));
    let view = rig
        .until(|v| matches!(v.problem, Some(Problem::Leftover(_))))
        .await;
    assert!(format!("{:?}", view.problem).contains("lt_listen_2"));
    assert_eq!(
        rig.devices().await,
        ["lt_listen", "lt_speak", "lt_listen_2"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_refused_addition_is_told_after_switching_the_profile() {
    let mut rig = Rig::new(CONFIG).await;
    rig.env.devices.fail_create.store(true, Ordering::SeqCst);
    rig.send(application("Radio", None));
    rig.send(Command::Pick("home".into()));
    rig.until(|v| matches!(v.addition, Addition::Refused(_)))
        .await;
    rig.send(Command::AdditionSeen);
    rig.until(|v| v.addition == Addition::None).await;
}

/// What a row translates into would change if it were taken for another kind.
#[tokio::test(start_paused = true)]
async fn the_kind_of_a_row_is_unknown_until_the_devices_are_read() {
    let mut rig = Rig::open(CONFIG, |env, _| {
        env.devices.fail_observe.store(true, Ordering::SeqCst);
    });
    let view = rig
        .until(|v| v.rows.len() == 3 && matches!(v.problem, Some(Problem::Audio(_))))
        .await;
    for row in &view.rows {
        assert_eq!(row.device, RowDevice::Unknown);
        assert_eq!(row.original, Original::Unavailable);
    }
    rig.env.devices.fail_observe.store(false, Ordering::SeqCst);
    rig.send(Command::Visible(true));
    let known = RowDevice::Microphone("mic".into());
    rig.until(|v| row(v, "speak").device == known).await;
    // A later failure forgets nothing.
    rig.env.devices.fail_observe.store(true, Ordering::SeqCst);
    let view = rig.until(|v| v.problem.is_some()).await;
    assert_eq!(row(&view, "speak").device, known);
}

#[tokio::test(start_paused = true)]
async fn an_input_is_there_whoever_made_it() {
    let config = CONFIG.replace("input = \"lt_listen_2\"", "input = \"cable\"");
    let mut rig = Rig::new(&config).await;
    assert_eq!(row(&rig.view.borrow(), "listen_2").from, None);
    rig.env.devices.foreign("cable", EndpointKind::Sink);
    rig.send(Command::Visible(true));
    let view = rig.until(|v| row(v, "listen_2").from.is_some()).await;
    assert_eq!(row(&view, "listen_2").from.as_deref(), Some("cable"));
}

// ---------------------------------------------------------------- without virtual devices

fn without_virtual_devices(config: &str) -> Rig {
    Rig::open(config, |env, _| {
        env.devices.no_virtual_devices.store(true, Ordering::SeqCst);
    })
}

/// A profile between real devices only.
const BY_HAND: &str = r#"
[providers.p]
kind = "fake"

[keys.paid]
provider = "p"
tier = "paid"
env_var = "PAID"

[[profiles]]
name = "main"
[[profiles.directions]]
id = "speak"
input = "mic"
target_language = "en"
key = "paid"
output = "headphones"
"#;

#[tokio::test(start_paused = true)]
async fn the_first_start_without_virtual_devices_waits_for_the_terminal() {
    let mut rig = without_virtual_devices("");
    rig.send(Command::Visible(true));
    rig.until(|v| v.loaded).await;
    let view = rig.settled().await;
    assert!(view.manual_setup);
    assert_eq!((view.wizard, view.problem), (None, None));

    Layout::new(rig.temp.path()).write_config(BY_HAND);
    let view = rig.until(|v| v.rows.len() == 1 && !v.keys.is_empty()).await;
    assert_eq!(view.rows[0].from.as_deref(), Some("mic"));
}

#[tokio::test(start_paused = true)]
async fn a_profile_without_virtual_devices_runs_without_a_warning() {
    let mut rig = without_virtual_devices(BY_HAND);
    rig.until(|v| v.control == Control::Start).await;
    rig.send(Command::Start);
    let view = rig
        .until(|v| v.rows[0].state == RowState::WaitingForSpeech)
        .await;
    assert_eq!((view.wizard, view.problem), (None, None));
}

#[tokio::test(start_paused = true)]
async fn deleting_the_last_profile_without_virtual_devices_opens_no_wizard() {
    let mut rig = without_virtual_devices(BY_HAND);
    rig.until(|v| v.profile.is_some()).await;
    rig.send(Command::DeleteProfile("main".into()));
    rig.until(|v| v.profile.is_none()).await;
    let view = rig.settled().await;
    assert_eq!((view.wizard, view.problem), (None, None));
    assert_eq!(view.control, Control::NoProfile);
}

#[tokio::test(start_paused = true)]
async fn without_a_translation_there_is_nothing_to_start_with_the_app() {
    let mut rig = without_virtual_devices("auto_start = true\n");
    rig.until(|v| v.loaded).await;
    let view = rig.settled().await;
    assert_eq!((view.wizard, view.problem), (None, None));
}

#[tokio::test(start_paused = true)]
async fn the_commands_are_those_still_to_run() {
    let (config, _) = BY_HAND.split_once("[[profiles.directions]]").unwrap();
    let mut rig = without_virtual_devices(&format!("{config}directions = []\n"));
    let view = rig.until(|v| v.loaded && !v.keys.is_empty()).await;
    let direction = "lt profiles add-direction main <id> --input <input> --language <code> \
                     --key <key> --output <output>";
    assert_eq!(view.commands, ["lt devices list", direction]);

    let mut rig = without_virtual_devices("");
    let view = rig.until(|v| v.loaded).await;
    assert_eq!(view.commands, lt_engine::MANUAL_SETUP);

    let mut rig = without_virtual_devices(BY_HAND);
    let view = rig.until(|v| v.loaded).await;
    assert_eq!(view.commands, [""; 0]);
}
