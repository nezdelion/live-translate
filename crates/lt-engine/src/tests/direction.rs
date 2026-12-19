//! 7.4: direction runner on fake backends, on the paused clock.

use std::sync::atomic::Ordering;
use std::time::Duration;

use lt_core::api::{DirectionState, EventKind, StartRequest};
use lt_core::provider::{ProviderError, ProviderErrorKind, SessionEvent};
use tokio::time::sleep;

use super::harness::{CONFIG, Harness};
use super::{audio, drain, settle};
use lt_testkit::{Connect, FakeSessionHandle, Played, chunk, retryable};

async fn start(h: &Harness) -> tokio::sync::mpsc::UnboundedSender<lt_core::ports::CaptureEvent> {
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    settle().await;
    h.audio.feed("video_in")
}

#[tokio::test(start_paused = true)]
async fn goaway_hands_over_without_resending_and_plays_old_output_first() {
    let h = Harness::new(Some(CONFIG));
    let mut events = h.engine.subscribe();
    let feed = start(&h).await;
    for id in 1..=3 {
        feed.send(chunk(id, true)).unwrap();
    }
    settle().await;
    h.kind.with_session(0, |s| s.emit(audio(10, 0.1)));
    h.kind.with_session(0, |s| s.emit(SessionEvent::GoAway));
    settle().await;
    assert_eq!(h.kind.session_count(), 2);
    feed.send(chunk(4, true)).unwrap();
    h.kind.with_session(1, |s| s.emit(audio(20, 0.1)));
    settle().await;
    h.kind.with_session(0, |s| s.emit(audio(11, 0.1)));
    settle().await;
    h.kind.end(0);
    settle().await;

    assert_eq!(
        h.kind.with_session(0, FakeSessionHandle::sent),
        [Some(1), Some(2), Some(3)]
    );
    assert_eq!(h.kind.with_session(1, FakeSessionHandle::sent), [Some(4)]);
    assert_eq!(
        h.outputs.log(0),
        [
            Played::Push(0, 10),
            Played::Push(0, 11),
            Played::End(0),
            Played::Push(1, 20)
        ]
    );
    let states: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::State { state, .. } => Some(state),
            _ => None,
        })
        .collect();
    assert!(
        states.ends_with(&[DirectionState::Reconnecting, DirectionState::Translating]),
        "{states:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn server_close_during_silence_waits_for_sound() {
    let h = Harness::new(Some(CONFIG));
    let feed = start(&h).await;
    // Loud audio captured 100 s ago (idle close 90 s), delivered late.
    let mut old = chunk(1, true);
    if let lt_core::ports::CaptureEvent::Chunk(c) = &mut old {
        c.captured_at -= Duration::from_secs(100);
    }
    feed.send(old).unwrap();
    settle().await;
    assert_eq!(h.kind.session_count(), 1);
    h.kind.end(0);
    settle().await;
    sleep(Duration::from_secs(120)).await;
    assert_eq!(h.kind.connects.load(Ordering::SeqCst), 1);

    feed.send(chunk(2, true)).unwrap();
    settle().await;
    assert_eq!(h.kind.session_count(), 2);
    assert_eq!(
        h.kind.with_session(1, FakeSessionHandle::sent).last(),
        Some(&Some(2))
    );
}

#[tokio::test(start_paused = true)]
async fn stop_during_backoff_makes_no_attempt() {
    let h = Harness::new(Some(CONFIG));
    h.kind.script(Connect::Fail(retryable()));
    let feed = start(&h).await;
    feed.send(chunk(1, true)).unwrap();
    settle().await;
    assert_eq!(h.kind.connects.load(Ordering::SeqCst), 1);
    h.engine.stop().await.unwrap();
    sleep(Duration::from_secs(60)).await;
    assert_eq!(h.kind.connects.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn capture_outage_counts_as_silence() {
    let h = Harness::new(Some(CONFIG));
    let mut events = h.engine.subscribe();
    let feed = start(&h).await;
    feed.send(chunk(1, true)).unwrap();
    settle().await;
    feed.send(lt_core::ports::CaptureEvent::Unavailable("gone".into()))
        .unwrap();
    settle().await;
    assert!(drain(&mut events).iter().any(|e| matches!(
        &e.kind,
        EventKind::State { state: DirectionState::SourceUnavailable, detail: Some(d), .. } if d == "gone"
    )));
    sleep(Duration::from_secs(2)).await;
    assert_eq!(
        h.kind.with_session(0, FakeSessionHandle::sent),
        [Some(1), None]
    );
    assert!(!h.kind.with_session(0, |s| s.closed.load(Ordering::SeqCst)));
    sleep(Duration::from_secs(90)).await;
    assert!(h.kind.with_session(0, |s| s.closed.load(Ordering::SeqCst)));
}

#[tokio::test(start_paused = true)]
async fn usage_totals_span_reconnects() {
    let h = Harness::new(Some(CONFIG));
    let feed = start(&h).await;
    for session in 0..3 {
        feed.send(chunk(1, true)).unwrap();
        settle().await;
        assert_eq!(h.kind.session_count(), session + 1);
        h.kind.with_session(session, |s| s.emit(audio(1, 0.5)));
        settle().await;
        h.kind.end(session);
        // Past any backoff, within speech.
        sleep(Duration::from_secs(5)).await;
    }
    let end = h.engine.stop().await.unwrap();
    let usage = end.usage[0].usage;
    let sent: usize = (0..3)
        .map(|i| {
            h.kind
                .with_session(i, |s| s.sent().iter().flatten().count())
        })
        .sum();
    #[allow(clippy::cast_precision_loss)]
    let expected = sent as f64 * 0.1;
    assert!(sent >= 3);
    assert!((usage.sent - expected).abs() < 1e-9, "{usage:?}");
    assert!((usage.received - 1.5).abs() < 1e-9, "{usage:?}");
}

#[tokio::test(start_paused = true)]
async fn h03_consecutive_goaways_keep_the_oldest_drain_and_audio_order() {
    use lt_core::api::Outcome;
    use lt_testkit::fatal;

    enum DuringDrain {
        Close,
        InterruptReplacement,
        FatalOldest,
    }
    let mut played = Vec::new();
    let mut oldest_fatal = false;
    for scenario in [
        DuringDrain::Close,
        DuringDrain::InterruptReplacement,
        DuringDrain::FatalOldest,
    ] {
        let h = Harness::new(Some(CONFIG));
        let feed = start(&h).await;
        feed.send(chunk(1, true)).unwrap();
        settle().await;
        h.kind.with_session(0, |s| {
            s.emit(audio(10, 0.1));
            s.emit(SessionEvent::GoAway);
        });
        settle().await;
        h.kind.with_session(1, |s| {
            s.emit(audio(20, 0.1));
            s.emit(SessionEvent::GoAway);
            s.emit(audio(21, 0.1));
        });
        settle().await;

        if matches!(scenario, DuringDrain::FatalOldest) {
            h.kind.with_session(0, |s| s.fail(fatal()));
            settle().await;
            oldest_fatal = h
                .engine
                .status()
                .await
                .last_outcome
                .is_some_and(|end| matches!(end.outcome, Outcome::Fatal(_)));
            continue;
        }
        h.kind.with_session(0, |s| s.emit(audio(11, 0.1)));
        if matches!(scenario, DuringDrain::InterruptReplacement) {
            h.kind
                .with_session(1, |s| s.emit(SessionEvent::Interrupted));
        }
        settle().await;
        h.kind.end(0);
        settle().await;
        h.kind.end(1);
        settle().await;
        h.kind.with_session(2, |s| s.emit(audio(30, 0.1)));
        settle().await;

        // The offline output has consumed no samples, so cancelling a turn
        // makes all of its queued audio inaudible.
        let log = h.outputs.log(0);
        let audible: Vec<_> = log
            .iter()
            .filter_map(|e| match e {
                Played::Push(turn, tag) if !log.contains(&Played::Cancel(*turn)) => Some(*tag),
                _ => None,
            })
            .collect();
        played.push(audible);
    }

    assert_eq!(
        (played, oldest_fatal),
        (vec![vec![10, 11, 20, 21, 30], vec![10, 11, 30]], true),
        "audio order, preserved audio after replacement interruption, and fatal outcome from the oldest drain"
    );
}

#[tokio::test(start_paused = true)]
async fn m01_goaway_retry_does_not_reopen_an_idle_run() {
    let h = Harness::new(Some(&format!("{CONFIG}close_after_silence_s = 10.0\n")));
    let feed = start(&h).await;
    feed.send(chunk(1, true)).unwrap();
    settle().await;
    tokio::time::advance(Duration::from_secs(8)).await;
    h.kind.script(Connect::Fail(retryable()));
    h.kind.with_session(0, |s| s.emit(SessionEvent::GoAway));
    settle().await;
    assert_eq!(h.kind.connects.load(Ordering::SeqCst), 2);
    tokio::time::advance(Duration::from_secs(3)).await;
    settle().await;
    h.kind.end(0);
    settle().await;
    tokio::time::advance(Duration::from_secs(2)).await;
    settle().await;
    assert_eq!(
        h.kind.connects.load(Ordering::SeqCst),
        2,
        "drain retry reopened after idle close"
    );
}

#[tokio::test(start_paused = true)]
async fn m02_backoff_counts_failed_setup_and_resets_after_stable_goaway() {
    let mut attempts = Vec::new();
    for stable_goaway in [false, true] {
        let h = Harness::new(Some(CONFIG));
        if stable_goaway {
            for _ in 0..3 {
                h.kind.script(Connect::Fail(retryable()));
            }
        }
        let feed = start(&h).await;
        feed.send(chunk(1, true)).unwrap();
        settle().await;
        if stable_goaway {
            for seconds in [2, 3, 5, 11] {
                tokio::time::advance(Duration::from_secs(seconds)).await;
                settle().await;
            }
            assert_eq!(h.kind.connects.load(Ordering::SeqCst), 4);
            h.kind.script(Connect::Fail(retryable()));
            h.kind.with_session(0, |s| s.emit(SessionEvent::GoAway));
            settle().await;
            h.kind.end(0);
            settle().await;
            tokio::time::advance(Duration::from_millis(1300)).await;
        } else {
            tokio::time::advance(Duration::from_secs(11)).await;
            feed.send(chunk(2, true)).unwrap();
            settle().await;
            h.kind.end(0);
        }
        settle().await;
        attempts.push(h.kind.connects.load(Ordering::SeqCst));
    }
    assert_eq!(
        attempts,
        [2, 6],
        "connect attempts after normal close and stable GoAway"
    );
}

#[tokio::test(start_paused = true)]
async fn m03_chunks_older_than_five_seconds_at_send_are_discarded() {
    let h = Harness::new(Some(CONFIG));
    let ready = h.kind.gate_connect();
    let feed = start(&h).await;
    feed.send(chunk(1, true)).unwrap();
    feed.send(chunk(2, true)).unwrap();
    settle().await;
    assert_eq!(h.kind.connects.load(Ordering::SeqCst), 1);
    tokio::time::advance(Duration::from_millis(5100)).await;
    feed.send(chunk(3, true)).unwrap();
    settle().await;
    ready.send(()).unwrap();
    settle().await;
    let audio: Vec<_> = h
        .kind
        .with_session(0, FakeSessionHandle::sent)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(audio, [3], "expired PCM reached the provider");
}

#[tokio::test(start_paused = true)]
async fn m05_received_usage_counts_pcm_discarded_during_drain() {
    let h = Harness::new(Some(CONFIG));
    let feed = start(&h).await;
    feed.send(chunk(1, true)).unwrap();
    settle().await;
    h.kind.with_session(0, |s| s.emit(SessionEvent::GoAway));
    settle().await;
    for i in 1..=4 {
        h.kind.with_session(1, |s| s.emit(audio(i, 10.0)));
    }
    settle().await;
    h.kind.end(0);
    settle().await;
    let usage = h.engine.stop().await.unwrap().usage[0].usage;
    assert!(
        (usage.received - 40.0).abs() < 1e-9,
        "received {} s, expected 40 s",
        usage.received
    );
}

#[tokio::test(start_paused = true)]
async fn m25_live_session_reports_usage_when_output_is_unavailable() {
    use lt_core::ports::OutputEvent;

    let h = Harness::new(Some(CONFIG));
    let mut events = h.engine.subscribe();
    let feed = start(&h).await;
    feed.send(chunk(1, true)).unwrap();
    settle().await;
    h.outputs
        .emit(0, OutputEvent::Unavailable("unplugged".into()));
    feed.send(chunk(2, true)).unwrap();
    settle().await;
    let run = h.engine.status().await.run.unwrap();
    assert_eq!(run.directions[0].state, DirectionState::OutputUnavailable);
    assert!(run.directions[0].usage.usage.sent >= 0.2);
    drain(&mut events);
    tokio::time::advance(Duration::from_secs(5)).await;
    settle().await;
    assert!(
        drain(&mut events).iter().any(|e| matches!(&e.kind,
            EventKind::Usage { usage } if usage[0].usage.sent >= 0.2
        )),
        "no usage event for the active session"
    );
}

#[tokio::test(start_paused = true)]
async fn m26_interrupting_the_new_session_preserves_the_previous_turn() {
    let h = Harness::new(Some(CONFIG));
    let feed = start(&h).await;
    feed.send(chunk(1, true)).unwrap();
    settle().await;
    h.kind.with_session(0, |s| s.emit(audio(10, 0.1)));
    settle().await;
    h.kind.end(0);
    settle().await;
    tokio::time::advance(Duration::from_secs(2)).await;
    settle().await;
    h.kind.with_session(1, |s| {
        s.emit(audio(20, 0.1));
        s.emit(SessionEvent::Interrupted);
    });
    settle().await;
    let played = h.outputs.log(0);
    let turn = |tag| {
        played
            .iter()
            .find_map(|e| match e {
                Played::Push(turn, sample) if *sample == tag => Some(*turn),
                _ => None,
            })
            .unwrap()
    };
    let (old, new) = (turn(10), turn(20));
    assert!(played.contains(&Played::Cancel(new)));
    assert!(
        !played.contains(&Played::Cancel(old)),
        "new-session interruption cancelled old speech: {played:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn r07_fresh_speech_waits_for_a_slot_when_two_sessions_are_draining() {
    let h = Harness::new(Some(&format!("{CONFIG}close_after_silence_s = 10.0\n")));
    let feed = start(&h).await;
    feed.send(chunk(1, true)).unwrap();
    settle().await;
    tokio::time::advance(Duration::from_secs(8)).await;
    settle().await;
    for session in 0..2 {
        h.kind
            .with_session(session, |s| s.emit(SessionEvent::GoAway));
        settle().await;
    }
    assert_eq!(h.kind.session_count(), 2);

    tokio::time::advance(Duration::from_secs(3)).await;
    settle().await;
    assert_eq!(
        h.engine.status().await.run.unwrap().directions[0].state,
        DirectionState::Idle
    );
    feed.send(chunk(2, true)).unwrap();
    settle().await;
    let while_both_drain = h.kind.connects.load(Ordering::SeqCst);

    h.kind.end(0);
    settle().await;
    assert_eq!(
        (while_both_drain, h.kind.connects.load(Ordering::SeqCst)),
        (2, 3),
        "a third connection must wait for a drain to close"
    );
    assert_eq!(h.kind.with_session(2, FakeSessionHandle::sent), [Some(2)]);
}

#[tokio::test(start_paused = true)]
async fn r08_closing_a_replacement_during_a_drain_seals_its_held_audio() {
    let mut audible_by_close = Vec::new();
    for idle_close in [false, true] {
        let h = Harness::new(Some(&format!("{CONFIG}close_after_silence_s = 10.0\n")));
        let feed = start(&h).await;
        feed.send(chunk(1, true)).unwrap();
        settle().await;
        h.kind.with_session(0, |s| {
            s.emit(audio(10, 0.1));
            s.emit(SessionEvent::GoAway);
        });
        settle().await;
        h.kind.with_session(1, |s| s.emit(audio(20, 0.1)));
        settle().await;

        if idle_close {
            tokio::time::advance(Duration::from_secs(11)).await;
            settle().await;
            assert!(h.kind.with_session(1, |s| s.closed.load(Ordering::SeqCst)));
            feed.send(chunk(2, true)).unwrap();
        } else {
            h.kind.end(1);
            settle().await;
            // Early clean close within STABLE backs off before opening the replacement.
            tokio::time::advance(Duration::from_secs(2)).await;
        }
        settle().await;
        assert_eq!(h.kind.session_count(), 3);
        h.kind.with_session(2, |s| {
            s.emit(audio(30, 0.1));
            s.emit(SessionEvent::Interrupted);
        });
        settle().await;
        h.kind.end(0);
        settle().await;

        let played = h.outputs.log(0);
        let audible: Vec<_> = played
            .iter()
            .filter_map(|e| match e {
                Played::Push(turn, tag) if !played.contains(&Played::Cancel(*turn)) => Some(*tag),
                _ => None,
            })
            .collect();
        audible_by_close.push(audible);
    }

    assert_eq!(
        audible_by_close,
        [vec![10, 20], vec![10, 20]],
        "the new session's interruption must preserve the preceding session's audio after either normal or idle close"
    );
}

#[tokio::test(start_paused = true)]
async fn r09_buffered_chunk_expires_while_the_previous_write_waits() {
    let h = Harness::new(Some(CONFIG));
    let mut events = h.engine.subscribe();
    let setup_ready = h.kind.gate_connect();
    let (sending, finish_first_send) = h.kind.gate_send();
    let feed = start(&h).await;
    feed.send(chunk(1, true)).unwrap();
    feed.send(chunk(2, true)).unwrap();
    settle().await;
    tokio::time::advance(Duration::from_millis(4900)).await;
    setup_ready.send(()).unwrap();
    sending.await.unwrap();

    tokio::time::advance(Duration::from_millis(200)).await;
    feed.send(chunk(3, true)).unwrap();
    finish_first_send.send(()).unwrap();
    settle().await;
    let sent: Vec<_> = h
        .kind
        .with_session(0, FakeSessionHandle::sent)
        .into_iter()
        .flatten()
        .collect();
    let warned = drain(&mut events).iter().any(|e| {
        matches!(
            &e.kind,
            EventKind::Warning { direction: Some(id), message }
                if id == "tv" && message.contains("dropped") && message.contains("0.1 s")
        )
    });

    assert_eq!(
        (sent, warned),
        (vec![1, 3], true),
        "sent audio and reported loss"
    );
}

#[tokio::test(start_paused = true)]
async fn r18_setup_with_goaway_hands_pending_input_to_the_replacement() {
    let h = Harness::new(Some(CONFIG));
    h.kind
        .script(Connect::WithInitialEvent(SessionEvent::GoAway));
    let feed = start(&h).await;
    feed.send(chunk(1, true)).unwrap();
    settle().await;

    assert_eq!(h.kind.session_count(), 2);
    let audio_sent = |session| {
        h.kind
            .with_session(session, FakeSessionHandle::sent)
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        (audio_sent(0), audio_sent(1)),
        (vec![], vec![1]),
        "pending PCM went to a session whose setup acknowledgement included GoAway"
    );
}

#[tokio::test]
async fn r18_fatal_error_at_setup_handoff_sends_no_buffered_audio() {
    let h = Harness::new(Some(CONFIG));
    h.kind.script(Connect::WithInitialError(ProviderError::new(
        ProviderErrorKind::InvalidKey,
        "key rejected",
    )));
    let feed = start(&h).await;
    feed.send(chunk(1, true)).unwrap();
    settle().await;

    assert_eq!(h.kind.session_count(), 1);
    assert_eq!(
        h.kind.with_session(0, FakeSessionHandle::sent),
        Vec::<Option<i16>>::new(),
        "buffered PCM went to a session that already reported a fatal error"
    );
}

#[tokio::test(start_paused = true)]
async fn r21_normal_close_after_failed_connects_reconnects_immediately() {
    let h = Harness::new(Some(CONFIG));
    for _ in 0..3 {
        h.kind.script(Connect::Fail(retryable()));
    }
    let feed = start(&h).await;
    feed.send(chunk(1, true)).unwrap();
    settle().await;
    for seconds in [2, 3, 5] {
        tokio::time::advance(Duration::from_secs(seconds)).await;
        settle().await;
    }
    assert_eq!(h.kind.connects.load(Ordering::SeqCst), 4);
    assert_eq!(h.kind.session_count(), 1);

    tokio::time::advance(Duration::from_secs(11)).await;
    feed.send(chunk(2, true)).unwrap();
    settle().await;
    h.kind.end(0);
    settle().await;
    assert_eq!(
        h.kind.connects.load(Ordering::SeqCst),
        5,
        "normal closure of a stable session during recent speech inherited earlier setup backoff"
    );
}

#[tokio::test(start_paused = true)]
async fn early_clean_close_backs_off_and_warns() {
    let h = Harness::new(Some(CONFIG));
    let mut events = h.engine.subscribe();
    let feed = start(&h).await;
    feed.send(chunk(1, true)).unwrap();
    settle().await;
    assert_eq!(h.kind.connects.load(Ordering::SeqCst), 1);

    // A clean close within 10 s of setup counts as a failed connect: backoff and warning.
    tokio::time::advance(Duration::from_secs(2)).await;
    feed.send(chunk(2, true)).unwrap();
    settle().await;
    h.kind.end(0);
    settle().await;
    assert_eq!(
        h.kind.connects.load(Ordering::SeqCst),
        1,
        "early clean close must not reconnect immediately"
    );
    tokio::time::advance(Duration::from_secs(2)).await;
    settle().await;
    assert_eq!(
        h.kind.connects.load(Ordering::SeqCst),
        2,
        "reconnect happens after the backoff delay"
    );
    let warned = drain(&mut events).iter().any(|e| {
        matches!(
            &e.kind,
            EventKind::Warning { message, .. } if message.contains("session ended")
        )
    });
    assert!(warned, "early clean close must emit a warning");
}
