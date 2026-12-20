//! `lt` processes next to each other: the run lease, commands refused while another process
//! runs, a killed owner, and the state lock held by a command in progress.

use std::os::unix::fs::MetadataExt;
use std::time::Duration;

use lt_e2e::fake::Script;
use lt_e2e::{AudioServer, Signal, wait_until};

use crate::{VIDEO_PROFILE, sandbox, video, video_with};

const SECOND: Duration = Duration::from_secs(1);

/// A second profile, to start while `video` runs.
const CALL_PROFILE: &str = r#"
[[profiles]]
name = "call"
[[profiles.directions]]
id = "call"
input = "e2e_in"
target_language = "en"
key = "paid"
output = "e2e_out"
"#;

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn second_run_exits_3_while_the_first_plays_without_a_gap() {
    let mut sb = sandbox();
    let (audio, fake) = video_with(
        &mut sb,
        Script::default(),
        &format!("{VIDEO_PROFILE}{CALL_PROFILE}"),
    );
    let mut output = audio.record("e2e_out");
    output.wait_linked(5 * SECOND);
    let mut lt = sb.lt(&["run", "video"]).spawn();
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    let wav = sb.path("tmp/stimulus.wav");
    Signal::new()
        .silence(0.5)
        .tone(300.0, 6.0)
        .silence(1.0)
        .write_wav(&wav);
    let mut player = audio.play("e2e_in", &wav);
    player.wait_linked(5 * SECOND);
    // The first run is playing an answer when the second one starts.
    fake.wait("an answer under way", 10 * SECOND, |r| {
        r.sessions
            .first()
            .filter(|s| s.sent_secs() >= 1.5)
            .map(|_| ())
    });
    let second = sb.lt(&["run", "call"]).run();
    second.expect_code(3);
    assert!(
        second
            .stderr
            .contains(&format!("profile `video` runs in process {}", lt.pid())),
        "names the profile and the pid:\n{second}"
    );
    player.wait(20 * SECOND).expect_code(0);
    let answered = fake.wait("the answer to end", 10 * SECOND, |r| {
        let s = r.sessions.first()?;
        (!s.turns_completed().is_empty()).then(|| s.answers.last().unwrap().t)
    });
    output.wait_recorded(answered, answered + 2 * SECOND, 10 * SECOND);
    lt.interrupt();
    lt.wait(10 * SECOND).expect_code(0);
    // One answer without a gap of 200 ms or more.
    let spans = output.stop().loud_spans(0.2);
    assert_eq!(spans.len(), 1, "a gap in the first run's output: {spans:?}");
    let length = (spans[0].end - spans[0].start).as_secs_f64();
    assert!(length >= 5.0, "the answer plays {length:.2} s");
    assert_eq!(fake.sessions().len(), 1, "the refused run opened a session");
}

/// Commands refused while another process runs, and fine after it stopped.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn commands_on_what_a_run_uses_exit_3_until_it_stops() {
    // (run, how it is named in the message, commands refused meanwhile and done after)
    type Row<'a> = (&'a [&'a str], &'a str, &'a [&'a [&'a str]]);
    let rows: [Row; 2] = [
        (
            &[
                "run",
                "--input",
                "e2e_in",
                "--language",
                "ru",
                "--key",
                "paid",
                "--output",
                "e2e_out",
            ],
            "an ad-hoc run runs in process",
            &[
                &["keys", "remove", "paid"],
                &["devices", "remove", "e2e_in"],
            ],
        ),
        (
            &["run", "video"],
            "profile `video` runs in process",
            &[&["profiles", "rename", "video", "film"]],
        ),
    ];
    for (run, named, commands) in rows {
        let mut sb = sandbox();
        // The ad-hoc run holds a key and a device that no saved profile uses.
        let profile = if run[1] == "video" { VIDEO_PROFILE } else { "" };
        let (audio, _fake) = video_with(&mut sb, Script::default(), profile);
        let mut lt = sb.lt(run).spawn();
        lt.wait_for_line("waiting for sound", 10 * SECOND);
        let before = sb.snapshot(&audio);
        for command in commands {
            let refused = sb.lt(command).run();
            refused.expect_code(3);
            assert!(
                refused.stderr.contains(&format!("{named} {}", lt.pid())),
                "{command:?} names the run:\n{refused}"
            );
        }
        assert_eq!(
            sb.snapshot(&audio),
            before,
            "{run:?}: a refusal changed something"
        );
        lt.interrupt();
        lt.wait(10 * SECOND).expect_code(0);
        for command in commands {
            sb.lt(command).run().expect_code(0);
        }
        assert_ne!(
            sb.snapshot(&audio),
            before,
            "{run:?}: nothing changed after the stop"
        );
    }
}

/// A saved profile run by another process: removing its key or device names that process
/// (exit 3), not the profile that refers to them; after the stop the usual refusal (exit 1).
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn a_profile_run_elsewhere_is_named_before_the_profile_that_refers_to_the_key_or_device() {
    let mut sb = sandbox();
    let (audio, _fake) = video(&mut sb, Script::default());
    let mut lt = sb.lt(&["run", "video"]).spawn();
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    let before = sb.snapshot(&audio);
    let commands: [&[&str]; 4] = [
        &["keys", "remove", "paid"],
        &["keys", "remove", "paid", "--if-exists"],
        &["devices", "remove", "e2e_in"],
        &["devices", "remove", "e2e_in", "--if-exists"],
    ];
    for command in commands {
        let refused = sb.lt(command).run();
        refused.expect_code(3);
        assert!(
            refused
                .stderr
                .contains(&format!("profile `video` runs in process {}", lt.pid())),
            "{command:?} names the run:\n{refused}"
        );
    }
    assert_eq!(sb.snapshot(&audio), before, "a refusal changed something");
    lt.interrupt();
    lt.wait(10 * SECOND).expect_code(0);
    for command in commands {
        let refused = sb.lt(command).run();
        refused.expect_code(1);
        assert!(
            refused.stderr.contains("used by profile `video`"),
            "{command:?} after the stop:\n{refused}"
        );
    }
    assert_eq!(sb.snapshot(&audio), before, "a refusal changed something");
}

/// The audio server cannot be read while another process runs the profile: removing its
/// device still names that process (exit 3) instead of failing on the graph.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn a_run_elsewhere_is_named_even_when_the_audio_graph_cannot_be_read() {
    let mut sb = sandbox();
    let (audio, _fake) = video(&mut sb, Script::default());
    let mut lt = sb.lt(&["run", "video"]).spawn();
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    let before = sb.snapshot(&audio);
    let shim = sb.shim();
    shim.fail("pw-dump", shim.count("pw-dump") + 1);
    let refused = sb.lt(&["devices", "remove", "e2e_in"]).run();
    refused.expect_code(3);
    assert!(
        refused
            .stderr
            .contains(&format!("profile `video` runs in process {}", lt.pid())),
        "names the run:\n{refused}"
    );
    assert_eq!(sb.snapshot(&audio), before, "a refusal changed something");
    lt.interrupt();
    lt.wait(10 * SECOND).expect_code(0);
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn a_killed_run_does_not_block_the_next() {
    let mut sb = sandbox();
    let (audio, _fake) = video(&mut sb, Script::default());
    let mut owner = sb.lt(&["run", "video"]).spawn();
    owner.wait_for_line("waiting for sound", 10 * SECOND);
    owner.kill();
    let killed = owner.wait(10 * SECOND);
    assert_eq!(killed.signal, Some(9), "{killed}");

    let mut next = sb.lt(&["run", "video"]).spawn();
    next.wait_for_line("waiting for sound", 10 * SECOND);
    next.interrupt();
    next.wait(10 * SECOND).expect_code(0);
    // What the dead owner held can be changed again.
    sb.lt(&["profiles", "rename", "video", "film"])
        .run()
        .expect_code(0);
    drop(audio);
}

/// Waiters on the file lock `inode`, from `/proc/locks` of the suite's PID namespace:
/// `(holders, waiters)` as process ids.
fn lock_users(inode: u64) -> (Vec<u32>, Vec<u32>) {
    let (mut holders, mut waiters) = (Vec::new(), Vec::new());
    let locks = std::fs::read_to_string("/proc/locks").unwrap_or_default();
    for line in locks.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let Some(at) = words.iter().position(|w| {
            w.rsplit(':').next() == Some(&inode.to_string()) && w.matches(':').count() == 2
        }) else {
            continue;
        };
        let Some(pid) = at.checked_sub(1).and_then(|i| words[i].parse::<u32>().ok()) else {
            continue;
        };
        if words.get(1) == Some(&"->") {
            waiters.push(pid);
        } else {
            holders.push(pid);
        }
    }
    (holders, waiters)
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn a_second_add_sink_waits_for_the_first_and_then_also_persists() {
    let sb = sandbox();
    let audio = AudioServer::start(&sb);
    let shim = sb.shim();
    let before = sb.snapshot(&audio);
    // The first command reads the config, then waits on its `pw-dump` call.
    let nth = shim.count("pw-dump") + 1;
    shim.hold("pw-dump", nth);
    let mut first = sb
        .lt(&["devices", "add-speaker", "first", "--persist"])
        .spawn();
    shim.wait_held("pw-dump", nth, 10 * SECOND);
    assert_eq!(
        sb.snapshot(&audio),
        before,
        "the held command wrote something"
    );

    let mut second = sb
        .lt(&["devices", "add-speaker", "second", "--persist"])
        .spawn();
    let lock = sb.path(&format!("{}/state.lock", lt_e2e::LEASE_DIR));
    let inode = std::fs::metadata(&lock)
        .unwrap_or_else(|e| panic!("{}: {e}", lock.display()))
        .ino();
    wait_until(
        "the second command to wait on state.lock",
        10 * SECOND,
        || {
            let (holders, waiters) = lock_users(inode);
            (holders.contains(&first.pid()) && waiters.contains(&second.pid())).then_some(())
        },
    );
    assert!(!second.exited(), "the second command did not wait");
    assert_eq!(
        sb.snapshot(&audio),
        before,
        "something was written meanwhile"
    );
    assert_eq!(shim.count("pw-dump"), nth, "the second command went on");

    shim.release("pw-dump", nth);
    first.wait(10 * SECOND).expect_code(0);
    second.wait(10 * SECOND).expect_code(0);
    let after = sb.snapshot(&audio);
    assert_eq!(after.endpoints, ["first", "second"]);
    let config = String::from_utf8(after.config.unwrap()).unwrap();
    let persistence = String::from_utf8(after.persistence.unwrap()).unwrap();
    for id in ["first", "second"] {
        assert!(config.contains(&format!("id = \"{id}\"")), "{config}");
        assert!(persistence.contains(id), "{persistence}");
    }
}
