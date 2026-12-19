//! Endpoints that disappear and come back during a run.
//!
//! The source and the output are test sinks (modules the test can unload and load again),
//! with spare sinks next to them as the place a wrong fallback would go. `lt`'s streams are
//! found through the registry history by `lt`'s pid; the output's recovery is measured in
//! PCM by a recorder that waited for the new node and linked before `lt` did.

use std::collections::BTreeSet;
use std::time::Duration;

use lt_e2e::fake::{Behavior, Script};
use lt_e2e::{AudioServer, Fake, Sandbox, Signal, mono, wait_until};

use crate::{MARKER, sandbox};

const SECOND: Duration = Duration::from_secs(1);
/// Pitch of the pending tail, the burst answer.
/// How long an endpoint stays away.
const OUTAGE: Duration = Duration::from_secs(5);

const PROFILE: &str = r#"
[[profiles]]
name = "outage"
[[profiles.directions]]
id = "tv"
input = "e2e_src"
target_language = "ru"
key = "paid"
output = "e2e_out"
close_after_silence_s = 10
"#;

/// Test sinks `e2e_src` and `e2e_out` with their module indexes, spare sinks next to them,
/// key `paid` approved for a fake running `script`, profile `outage`.
fn setup(sb: &mut Sandbox, script: Script) -> (AudioServer, Fake, [u64; 2]) {
    let audio = AudioServer::start(sb);
    for spare in ["spare_a", "spare_b"] {
        audio.load_null_sink(spare);
    }
    let modules = ["e2e_src", "e2e_out"].map(|name| audio.load_null_sink(name));
    let key = sb.dummy_key("paid");
    sb.set_env("GEMINI_API_KEY", &key);
    let fake = Fake::start(script.key("paid", &key));
    sb.set_endpoint(&fake.endpoint());
    sb.lt(&["keys", "approve", "paid"]).run().expect_code(0);
    sb.edit_config(&format!("cat >> \"$1\" <<'EOF'\n{PROFILE}EOF"))
        .expect_code(0);
    (audio, fake, modules)
}

/// `lt`'s links from the registry history: `(outgoing, peer name)` and when each appeared.
fn links(audio: &AudioServer, pid: u32) -> Vec<(bool, String, Duration)> {
    audio.sync();
    audio
        .graph()
        .links_of_pid(pid)
        .iter()
        .map(|l| {
            (
                l.outgoing,
                l.peer_name().unwrap_or("?").to_owned(),
                l.link.added,
            )
        })
        .collect()
}

/// `lt`'s streams were never linked to anything but the profile's endpoints.
#[track_caller]
fn assert_no_other_link(audio: &AudioServer, pid: u32, when: &str) {
    let peers: BTreeSet<_> = links(audio, pid)
        .into_iter()
        .map(|(outgoing, peer, _)| (outgoing, peer))
        .collect();
    let allowed = BTreeSet::from([(false, "e2e_src".to_owned()), (true, "e2e_out".to_owned())]);
    assert!(
        peers.is_subset(&allowed),
        "{when}: `lt` was linked to another endpoint: {peers:?}"
    );
}

/// Waits until `lt` has a link in direction `outgoing` to `peer` that appeared after `after`;
/// returns when it appeared.
fn wait_link(
    audio: &AudioServer,
    pid: u32,
    outgoing: bool,
    peer: &str,
    after: Duration,
) -> Duration {
    wait_until(&format!("`lt` to link to {peer}"), 10 * SECOND, || {
        links(audio, pid)
            .into_iter()
            .find(|(o, p, t)| *o == outgoing && p == peer && *t > after)
            .map(|(_, _, t)| t)
    })
}

/// Starts `lt run outage` and waits until both streams are linked to the right endpoints.
fn start(sb: &Sandbox, audio: &AudioServer) -> lt_e2e::Proc {
    let mut lt = sb.lt(&["run", "outage"]).spawn();
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    wait_link(audio, lt.pid(), false, "e2e_src", Duration::ZERO);
    wait_link(audio, lt.pid(), true, "e2e_out", Duration::ZERO);
    lt
}

fn stimulus(sb: &Sandbox, name: &str, signal: &Signal) -> std::path::PathBuf {
    let path = sb.path(&format!("tmp/{name}.wav"));
    signal.write_wav(&path);
    path
}

/// The output is unloaded for 5 s while a marked answer plays and is loaded again: `output
/// unavailable` is shown, `lt` links to nothing else meanwhile, and its link and the pending
/// rest of the answer are back within 1 s of the node's return.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn output_removed_and_recreated_resumes_the_pending_tail_within_a_second() {
    let mut sb = sandbox();
    // The answer is one burst, so nothing new arrives while the output is away.
    let script = Script::default().session(|_| Behavior::Burst {
        secs: 5.0,
        marker: Some(MARKER),
    });
    let (audio, fake, [_, out_module]) = setup(&mut sb, script);
    let before = audio.record("e2e_out");
    before.wait_linked(5 * SECOND);
    let mut lt = start(&sb, &audio);
    assert_no_other_link(&audio, lt.pid(), "before the outage");

    let wav = stimulus(
        &sb,
        "tone",
        &Signal::new().silence(0.5).tone(300.0, 1.0).silence(1.5),
    );
    let player = audio.play("e2e_src", &wav);
    player.wait_linked(5 * SECOND);
    crate::wait_marker_audible(&before, 20 * SECOND);

    audio.unload_module(out_module);
    let gone = mono();
    lt.wait_for_line("output unavailable", 10 * SECOND);
    // A probe that waits for the node: it links before `lt` can.
    let mut after = audio.record("e2e_out");
    std::thread::sleep(OUTAGE.saturating_sub(mono() - gone));
    assert_no_other_link(&audio, lt.pid(), "during the outage");

    audio.load_null_sink("e2e_out");
    audio.sync();
    let returned = audio
        .graph()
        .node("e2e_out")
        .expect("the node is back")
        .added;
    let probe_linked = after.wait_linked(5 * SECOND);
    let lt_linked = wait_link(&audio, lt.pid(), true, "e2e_out", returned);
    // The probe waited for the node, but creating its stream takes a few milliseconds more
    // than `lt` needs to re-link, so it may start recording a little after `lt`. That blurs
    // the measured start of the tail by at most this much, far below the bound of 1 s.
    let blur = Duration::from_millis(100);
    assert!(
        probe_linked <= lt_linked + blur && probe_linked - returned <= blur,
        "the probe linked too late to measure the tail (node back {returned:?}, probe \
         {probe_linked:?}, lt {lt_linked:?}): inconclusive"
    );
    assert!(
        lt_linked - returned <= SECOND,
        "`lt` linked {:?} after the node returned",
        lt_linked - returned
    );
    after.wait_recorded(returned, returned + 2 * SECOND, 10 * SECOND);
    let recording = after.stop();
    let start = recording
        .loud_spans(0.2)
        .first()
        .expect("the pending tail plays")
        .start;
    assert!(
        start - returned <= SECOND,
        "the tail was audible {:?} after the node returned",
        start - returned
    );
    let ms = Duration::from_millis;
    recording
        .check_bands(start + ms(100), start + ms(600), &[MARKER], &[440.0])
        .unwrap();
    assert_no_other_link(&audio, lt.pid(), "after the outage");
    assert_eq!(fake.sessions().len(), 1, "one session served all of it");
    lt.interrupt();
    lt.wait(10 * SECOND).expect_code(0);
}

/// The source is unloaded for 5 s and loaded again: `source unavailable` is shown, `lt`
/// captures nothing else meanwhile, its capture link is back within 1 s of the node's
/// return, and a tone played into the new node is translated.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn source_removed_and_recreated_is_captured_again_within_a_second() {
    let mut sb = sandbox();
    let (audio, fake, [src_module, _]) = setup(&mut sb, Script::default());
    let mut output = audio.record("e2e_out");
    output.wait_linked(5 * SECOND);
    let mut lt = start(&sb, &audio);
    assert_no_other_link(&audio, lt.pid(), "before the outage");

    audio.unload_module(src_module);
    let gone = mono();
    lt.wait_for_line("source unavailable", 10 * SECOND);
    std::thread::sleep(OUTAGE.saturating_sub(mono() - gone));
    assert_no_other_link(&audio, lt.pid(), "during the outage");

    audio.load_null_sink("e2e_src");
    audio.sync();
    let returned = audio
        .graph()
        .node("e2e_src")
        .expect("the node is back")
        .added;
    let linked = wait_link(&audio, lt.pid(), false, "e2e_src", returned);
    assert!(
        linked - returned <= SECOND,
        "`lt` captured again {:?} after the node returned",
        linked - returned
    );

    let wav = stimulus(
        &sb,
        "tone",
        &Signal::new().silence(0.5).tone(300.0, 2.0).silence(1.0),
    );
    let player = audio.play("e2e_src", &wav);
    player.wait_linked(5 * SECOND);
    let answered = fake.wait("the tone to be translated", 15 * SECOND, |r| {
        let s = r.sessions.first()?;
        (!s.turns_completed().is_empty()).then(|| s.answers.last().unwrap().t)
    });
    output.wait_recorded(answered, answered + 2 * SECOND, 10 * SECOND);
    assert_no_other_link(&audio, lt.pid(), "after the outage");
    lt.interrupt();
    lt.wait(10 * SECOND).expect_code(0);
    let recording = output.stop();
    let answer = recording
        .loud_spans(0.2)
        .first()
        .expect("the answer plays")
        .clone();
    let ms = Duration::from_millis;
    recording
        .check_bands(
            answer.start + ms(200),
            answer.end - ms(200),
            &[440.0],
            &[880.0, 660.0, 300.0],
        )
        .unwrap();
}
