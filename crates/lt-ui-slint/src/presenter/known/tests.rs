//! The state table on hand-made facts, one row of it after another.

use lt_engine::api::{DirectionStatus, DirectionUsage, PassthroughStatus, Presence, Usage};
use lt_engine::config::{Device, Profile, Tier};
use lt_engine::cost::Cost;
use lt_engine::ports::Origin;

use super::*;

const PROFILE: &str = "main";

fn usage(row: &str, fatal: bool) -> DirectionUsage {
    DirectionUsage {
        direction: row.into(),
        key: "paid".into(),
        keys: Vec::new(),
        usage: Usage::default(),
        cost: Cost {
            estimate_usd: 0.0,
            tier: Tier::Paid,
            free_tier_used: false,
        },
        fatal,
    }
}

fn fatal_error(kind: Option<ProviderErrorKind>) -> FatalError {
    FatalError {
        direction: Some("tv".into()),
        key: None,
        kind,
        message: "boom".into(),
    }
}

fn status(state: DirectionState) -> Status {
    Status {
        run: Some(RunStatus {
            run_id: 1,
            profile: Some(PROFILE.into()),
            directions: vec![DirectionStatus {
                direction: "tv".into(),
                state,
                usage: usage("tv", false),
                error: None,
            }],
            removed_usage: Vec::new(),
        }),
        last_outcome: None,
        seq: 0,
    }
}

fn state_event(state: DirectionState, detail: Option<&str>) -> Event {
    Event {
        run_id: Some(1),
        seq: 0,
        kind: EventKind::State {
            direction: "tv".into(),
            state,
            detail: detail.map(str::to_owned),
        },
    }
}

/// Row `tv` of `main`, from an LT speaker that one application plays into, in state `state`.
fn known(state: DirectionState) -> Known {
    let device = Device {
        id: "lt_listen_2".into(),
        kind: DeviceKind::Speaker,
        description: "LT · TV".into(),
        persist: true,
        passthrough: Some("hdmi".into()),
        original_volume: None,
    };
    let mut known = Known {
        catalog: Catalog {
            profiles: vec![Profile {
                name: PROFILE.into(),
                directions: vec![Direction::new("tv", "lt_listen_2", "de", "paid")],
            }],
            ..Catalog::default()
        },
        devices: Some(DeviceList {
            endpoints: Vec::new(),
            devices: vec![DeviceStatus {
                presence: Presence::Present,
                passthrough: Some(PassthroughStatus {
                    target: "hdmi".into(),
                    original_volume: 0.15,
                    volume: Some(1.0),
                    target_volume: Some(1.0),
                    reason: Some(PassthroughReason::Translating),
                    applied: Some(true),
                    link: PassthroughLink::Linked,
                    owner: None,
                }),
                clients: vec!["Player".into()],
                device,
            }],
            orphans: Vec::new(),
            default_sink: None,
            other_run: None,
        }),
        keys: vec![KeyInfo {
            name: "paid".into(),
            provider: "p".into(),
            tier: Tier::Paid,
            env_var: None,
            value: Ok(Some((Origin::SecretStore, 10))),
            approved: true,
            warning: None,
        }],
        ..Known::default()
    };
    known.set_status(status(state));
    known
}

fn state(known: &Known) -> RowState {
    known.view().rows[0].state.clone()
}

fn device(known: &mut Known) -> &mut DeviceStatus {
    &mut known.devices.as_mut().unwrap().devices[0]
}

fn original(known: &mut Known) -> &mut PassthroughStatus {
    device(known).passthrough.as_mut().unwrap()
}

#[test]
fn each_state_of_the_table_overrides_the_ones_below_it() {
    // From the lowest priority up: every step keeps the facts of the steps before it.
    let mut k = known(DirectionState::Idle);
    assert_eq!(state(&k), RowState::WaitingForSpeech);
    k.set_status(status(DirectionState::Translating));
    assert_eq!(state(&k), RowState::Translating { phrase: None });
    assert_eq!(k.view().icon, Icon::Working);
    device(&mut k).clients.clear();
    assert_eq!(state(&k), RowState::NothingConnected);
    k.set_status(status(DirectionState::Starting));
    assert_eq!(state(&k), RowState::Starting);
    k.set_status(status(DirectionState::Reconnecting));
    assert_eq!(state(&k), RowState::Reconnecting);
    assert_eq!(k.view().icon, Icon::Working);

    original(&mut k).reason = Some(PassthroughReason::TranslationLost);
    let attention = [
        (DirectionState::Reconnecting, None),
        (DirectionState::OutputUnavailable, Some("no hdmi")),
        (DirectionState::SourceUnavailable, Some("no source")),
        (DirectionState::Error, Some("boom")),
    ];
    let expected = [
        RowState::NoAnswer {
            original_plays: true,
        },
        RowState::NoOutput(Some("no hdmi".into())),
        RowState::NoSource(Some("no source".into())),
        RowState::Failed(Cause::Other("boom".into())),
    ];
    for ((direction, reason), expected) in attention.into_iter().zip(expected) {
        k.event(state_event(direction, reason));
        k.set_status(status(direction));
        assert_eq!(state(&k), expected);
        assert_eq!(k.view().icon, Icon::Attention, "{expected:?}");
    }

    // The error outlives the run, unlike the icon.
    k.set_status(Status {
        run: None,
        ..status(DirectionState::Error)
    });
    assert_eq!(state(&k), RowState::Failed(Cause::Other("boom".into())));
    assert_eq!(k.view().icon, Icon::Stopped);
    k.catalog.profiles[0].directions[0].enabled = false;
    assert_eq!(state(&k), RowState::Off);
}

#[test]
fn a_row_without_a_run_is_stopped_and_starts_with_the_profile() {
    let mut k = known(DirectionState::Idle);
    k.set_status(Status {
        run: None,
        ..status(DirectionState::Idle)
    });
    assert_eq!(state(&k), RowState::Stopped);
    k.starting = true;
    assert_eq!(state(&k), RowState::Starting);
    assert_eq!(k.view().control, Control::Stop);
}

#[test]
fn the_original_plays_only_through_a_linked_passthrough_that_is_not_silent() {
    let mut k = known(DirectionState::Translating);
    original(&mut k).reason = Some(PassthroughReason::TranslationLost);
    for (link, volume, original_plays) in [
        (PassthroughLink::Linked, Some(1.0), true),
        (PassthroughLink::Linked, Some(0.0), false),
        (PassthroughLink::Linked, None, false),
        (PassthroughLink::Waiting, Some(1.0), false),
        (PassthroughLink::Missing, None, false),
    ] {
        original(&mut k).link = link;
        original(&mut k).volume = volume;
        assert_eq!(state(&k), RowState::NoAnswer { original_plays });
    }
    device(&mut k).passthrough = None;
    assert_eq!(state(&k), RowState::Translating { phrase: None });
}

#[test]
fn the_cause_of_an_error_names_what_to_do_about_the_key() {
    let mut k = known(DirectionState::Error);
    assert_eq!(state(&k), RowState::Failed(Cause::Unknown));
    for (kind, cause) in [
        (Some(ProviderErrorKind::InvalidKey), Cause::KeyRejected),
        (
            Some(ProviderErrorKind::PermissionDenied),
            Cause::KeyRejected,
        ),
        (
            Some(ProviderErrorKind::Unsupported),
            Cause::Other("boom".into()),
        ),
        (None, Cause::Other("boom".into())),
    ] {
        let mut failed = status(DirectionState::Error);
        failed.run.as_mut().unwrap().directions[0].error = Some(fatal_error(kind));
        k.set_status(failed);
        assert_eq!(state(&k), RowState::Failed(cause));
    }
    k.keys[0].approved = false;
    assert_eq!(state(&k), RowState::Failed(Cause::KeyNotApproved));
    k.keys[0].value = Ok(None);
    assert_eq!(state(&k), RowState::Failed(Cause::KeyEmpty));
}

#[test]
fn a_run_that_failed_among_missed_events_leaves_its_errors() {
    let mut k = known(DirectionState::Translating);
    k.lagged();
    k.set_status(Status {
        run: None,
        last_outcome: Some(RunEnd {
            run_id: 1,
            outcome: Outcome::Fatal(fatal_error(None)),
            usage: vec![usage("tv", true)],
        }),
        seq: 0,
    });
    assert_eq!(state(&k), RowState::Failed(Cause::Other("boom".into())));
}

#[test]
fn a_phrase_without_an_end_keeps_only_its_tail() {
    let mut phrase = Phrase::default();
    for _ in 0..PHRASE {
        phrase.append("я");
    }
    phrase.append("end");
    assert_eq!(phrase.text.chars().count(), PHRASE);
    assert!(phrase.text.ends_with("яend"));
}

#[test]
fn an_error_whose_event_was_missed_stays_after_stop() {
    let mut known = known(DirectionState::Translating);
    known.lagged();
    known.set_status(status(DirectionState::Error));
    known.set_status(Status {
        run: None,
        last_outcome: Some(RunEnd {
            run_id: 1,
            outcome: Outcome::Stopped,
            usage: vec![usage("tv", true)],
        }),
        seq: 0,
    });
    assert!(matches!(known.view().rows[0].state, RowState::Failed(_)));
}
