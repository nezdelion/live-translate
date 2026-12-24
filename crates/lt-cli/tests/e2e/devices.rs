//! Managed devices at the start of a run, and their rollback when the audio server fails
//! part-way (through the `pactl` shim, which fails chosen calls).

use std::time::Duration;

use lt_e2e::fake::Script;
use lt_e2e::{AudioServer, PERSISTENCE, RATE, Sandbox, Signal, analysis};

use crate::{VIDEO_PROFILE, sandbox, video_with};

const SECOND: Duration = Duration::from_secs(1);

/// Profile `video` playing into virtual microphone `vmic`.
fn mic_profile() -> String {
    VIDEO_PROFILE.replace("output = \"e2e_out\"", "output = \"vmic\"")
}

/// Starts `lt run video`, waits for its idle state and stops it.
#[track_caller]
fn starts(sb: &Sandbox) {
    let mut lt = sb.lt(&["run", "video"]).spawn();
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    lt.interrupt();
    lt.wait(10 * SECOND).expect_code(0);
}

/// Starting a profile recreates its missing managed devices: a sink the server lost, and a
/// microphone with one half missing (rebuilt whole, each endpoint once).
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn missing_managed_devices_are_recreated_at_start() {
    let mut sb = sandbox();
    let (mut audio, fake) = video_with(&mut sb, Script::default(), &mic_profile());
    let baseline = ["e2e_in", "e2e_out"];
    sb.lt(&["devices", "add-mic", "vmic"]).run().expect_code(0);
    assert_eq!(
        sb.snapshot(&audio).endpoints,
        ["e2e_in", "e2e_out", "vmic", "vmic_play"]
    );

    // The server forgets everything that is not persistent.
    audio.restart();
    audio.load_null_sink("e2e_out");
    let idle = sb.snapshot(&audio).endpoints;
    assert!(
        !idle
            .iter()
            .any(|e| baseline[0] == e || e.starts_with("vmic")),
        "{idle:?}"
    );
    starts(&sb);
    assert_eq!(
        sb.snapshot(&audio).endpoints,
        ["e2e_in", "e2e_out", "vmic", "vmic_play"],
        "the sink and both halves of the microphone are back, once each"
    );

    // Only the source half of the microphone goes.
    let modules = audio.pactl(&["list", "short", "modules"]);
    let source = modules
        .lines()
        .find(|l| l.contains("source_name=vmic"))
        .and_then(|l| l.split('\t').next())
        .and_then(|i| i.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("the source module of vmic:\n{modules}"));
    audio.unload_module(source);
    lt_e2e::wait_until("the source to go", 5 * SECOND, || {
        (!sb.snapshot(&audio).endpoints.contains(&"vmic".to_owned())).then_some(())
    });
    assert_eq!(
        sb.snapshot(&audio).endpoints,
        ["e2e_in", "e2e_out", "vmic_play"]
    );
    starts(&sb);
    assert_eq!(
        sb.snapshot(&audio).endpoints,
        ["e2e_in", "e2e_out", "vmic", "vmic_play"],
        "the half-missing microphone is whole again"
    );
    assert!(
        fake.records().connections.is_empty(),
        "no sound, no session"
    );
}

/// A missing foreign endpoint fails the start naming it, before any module is created, any
/// setup reaches the fake or the run lease is kept.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn missing_foreign_endpoint_fails_the_start_with_nothing_created() {
    let mut sb = sandbox();
    let profile = VIDEO_PROFILE.replace("output = \"e2e_out\"", "output = \"ext\"");
    let (mut audio, fake) = video_with(&mut sb, Script::default(), &profile);
    // Both the managed sink and the foreign output are absent (and `ext` always was).
    audio.restart();
    let empty = sb.snapshot(&audio);
    for _ in 0..2 {
        let run = sb.lt(&["run", "video"]).run();
        run.expect_code(1);
        assert!(
            run.stderr.contains("endpoint `ext` not found"),
            "names the endpoint:\n{run}"
        );
        // Not blocked by a lease from the first try (that would be exit 3).
        assert_eq!(sb.snapshot(&audio), empty, "something was created");
    }
    assert!(fake.records().connections.is_empty(), "connected anyway");
    // Once `ext` exists the same start works, and creates `e2e_in`.
    audio.load_null_sink("ext");
    starts(&sb);
    assert!(sb.snapshot(&audio).endpoints.contains(&"e2e_in".to_owned()));
}

/// Adding a persistent microphone whose second module fails leaves no half and changes no
/// file; the same command then succeeds.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn a_microphone_whose_second_half_fails_leaves_nothing_behind() {
    let sb = sandbox();
    let audio = AudioServer::start(&sb);
    // A known persistence file and config to compare with.
    sb.lt(&["devices", "add-speaker", "keep", "--persist"])
        .run()
        .expect_code(0);
    let before = sb.snapshot(&audio);
    assert!(before.persistence.is_some());
    let shim = sb.shim();
    // The sink of the microphone loads, then its source fails.
    shim.fail("load-module", shim.count("load-module") + 2);
    let failed = sb.lt(&["devices", "add-mic", "vm", "--persist"]).run();
    failed.expect_code(1);
    assert!(!failed.stderr.is_empty(), "no error shown:\n{failed}");
    assert_eq!(
        sb.snapshot(&audio),
        before,
        "the failed add left something:\n{failed}"
    );
    assert_eq!(before.endpoints, ["keep"]);
    sb.lt(&["devices", "add-mic", "vm", "--persist"])
        .run()
        .expect_code(0);
    assert_eq!(sb.snapshot(&audio).endpoints, ["keep", "vm", "vm_play"]);
}

/// Removing a persisted microphone whose source unloads but whose sink does not: the device
/// is reported partly removed, the sink stays, config and persistence are intact; a repeat
/// removes the rest and both entries.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn a_partly_failed_removal_is_completed_by_a_repeat() {
    let sb = sandbox();
    let audio = AudioServer::start(&sb);
    sb.lt(&["devices", "add-mic", "vm", "--persist"])
        .run()
        .expect_code(0);
    let before = sb.snapshot(&audio);
    let shim = sb.shim();
    // The source goes first, then the sink fails.
    let unloads = shim.count("unload-module");
    shim.fail("unload-module", unloads + 2);
    let failed = sb.lt(&["devices", "remove", "vm"]).run();
    failed.expect_code(1);
    assert!(
        failed.stderr.contains("device `vm` partially removed"),
        "{failed}"
    );
    let calls: Vec<_> = shim
        .calls()
        .into_iter()
        .filter(|c| c.op == "unload-module" && c.nth > unloads)
        .map(|c| (c.nth - unloads, c.injected, c.code))
        .collect();
    assert_eq!(
        calls,
        [(1, false, Some(0)), (2, true, Some(1))],
        "the source unload succeeded, the sink unload failed"
    );
    let partial = sb.snapshot(&audio);
    assert_eq!(partial.endpoints, ["vm_play"], "only the sink is left");
    assert_eq!(partial.config, before.config, "config changed");
    assert_eq!(
        partial.persistence, before.persistence,
        "persistence changed"
    );
    assert_eq!(partial.bindings, before.bindings);
    // Until the repeat the list shows the device as core `virtual-devices` names the state.
    let list = sb.lt(&["devices", "list"]).run();
    list.expect_code(0);
    let line = list.stdout.lines().find(|l| l.starts_with("vm  "));
    assert!(
        line.is_some_and(|l| l.contains("partially removed")),
        "the device is not listed as partially removed:\n{list}"
    );

    sb.lt(&["devices", "remove", "vm"]).run().expect_code(0);
    let list = sb.lt(&["devices", "list"]).run();
    assert!(
        !list.stdout.lines().any(|l| l.starts_with("vm  ")),
        "{list}"
    );
    let after = sb.snapshot(&audio);
    assert!(
        after.endpoints.is_empty() || after.endpoints == ["auto_null"],
        "{after:?}"
    );
    let config = String::from_utf8(after.config.unwrap_or_default()).unwrap();
    assert!(
        !config.contains("vm"),
        "the device is still in the config:\n{config}"
    );
    let persistence = String::from_utf8(after.persistence.unwrap_or_default()).unwrap();
    assert!(!persistence.contains("vm"), "{persistence}");
}

/// An operation that must write the persistence file fails on a file `lt` did not create,
/// leaving the graph, the config and that file as they were, and unloading nothing.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn a_foreign_persistence_file_stops_operations_that_write_it() {
    // (command, command that creates device x before the foreign file appears)
    let rows: [(&[&str], Option<&[&str]>); 3] = [
        (&["devices", "add-speaker", "y", "--persist"], None),
        (
            &["devices", "persist", "x", "on"],
            Some(&["devices", "add-speaker", "x"]),
        ),
        (
            &["devices", "remove", "x"],
            Some(&["devices", "add-speaker", "x", "--persist"]),
        ),
    ];
    for (command, setup) in rows {
        let sb = sandbox();
        let audio = AudioServer::start(&sb);
        if let Some(setup) = setup {
            sb.lt(setup).run().expect_code(0);
        }
        let file = sb.path(PERSISTENCE);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "# somebody else's file\n").unwrap();
        let before = sb.snapshot(&audio);
        let shim = sb.shim();
        let unloads = shim.count("unload-module");
        let failed = sb.lt(command).run();
        failed.expect_code(1);
        assert!(
            failed.stderr.contains("live-translate-devices.conf"),
            "{command:?} names the file:\n{failed}"
        );
        assert_eq!(
            shim.count("unload-module"),
            unloads,
            "{command:?} unloaded a module:\n{failed}"
        );
        assert_eq!(sb.snapshot(&audio), before, "{command:?} changed something");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "# somebody else's file\n"
        );
    }
}

/// Restores write access to a directory when dropped, so the sandbox can be removed.
struct ReadOnly(std::path::PathBuf);

impl ReadOnly {
    fn new(dir: &std::path::Path) -> Self {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        Self(dir.to_owned())
    }
}

impl Drop for ReadOnly {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

/// A persistent device whose own, readable persistence file sits in a directory `lt` cannot
/// write to: the removal is refused before anything is unloaded, so the sink stays live and
/// every file as it was.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn removing_a_persistent_device_with_an_unwritable_persistence_dir_unloads_nothing() {
    let sb = sandbox();
    let audio = AudioServer::start(&sb);
    sb.lt(&["devices", "add-speaker", "x", "--persist"])
        .run()
        .expect_code(0);
    let before = sb.snapshot(&audio);
    assert!(before.persistence.is_some());
    let file = sb.path(PERSISTENCE);
    let _guard = ReadOnly::new(file.parent().unwrap());
    let shim = sb.shim();
    let unloads = shim.count("unload-module");
    let failed = sb.lt(&["devices", "remove", "x"]).run();
    failed.expect_code(1);
    assert!(!failed.stderr.is_empty(), "no error shown:\n{failed}");
    assert_eq!(
        shim.count("unload-module"),
        unloads,
        "a module was unloaded before the write failed:\n{failed}"
    );
    assert_eq!(
        sb.snapshot(&audio),
        before,
        "the failed removal changed something:\n{failed}"
    );
    assert_eq!(before.endpoints, ["x"]);
}

/// With a run active in one `lt` process, `lt devices list` in another lists no client for
/// the run's speaker nor for the managed speaker it plays into; a `pw-play` stream into the
/// input speaker is listed as a client while the running translation still is not.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn speaker_clients_list_external_player_and_skip_active_run() {
    let mut sb = sandbox();
    let profile = VIDEO_PROFILE.replace("output = \"e2e_out\"", "output = \"e2e_tv\"");
    let (audio, _fake) = video_with(&mut sb, Script::default(), &profile);
    sb.lt(&["devices", "add-speaker", "e2e_tv"])
        .run()
        .expect_code(0);

    let mut lt = sb.lt(&["run", "video"]).spawn();
    lt.wait_for_line("waiting for sound", 10 * SECOND);

    // Active run in another process must not be listed as a client.
    let list = sb.lt(&["devices", "list"]).run();
    list.expect_code(0);
    let line = list
        .stdout
        .lines()
        .find(|l| l.starts_with("e2e_in  "))
        .unwrap_or_else(|| panic!("missing e2e_in line:\n{list}"));
    assert!(
        line.ends_with("  clients: -"),
        "active run appeared as client:\n{list}"
    );

    // External `pw-play` stream into `e2e_in` is listed; the active run still is not.
    let wav = sb.path("tmp/client.wav");
    Signal::new().silence(10.0).write_wav(&wav);
    let player = audio.play("e2e_in", &wav);
    player.wait_linked(10 * SECOND);

    let list = sb.lt(&["devices", "list"]).run();
    list.expect_code(0);
    let line = list
        .stdout
        .lines()
        .find(|l| l.starts_with("e2e_in  "))
        .unwrap_or_else(|| panic!("missing e2e_in line:\n{list}"));
    let (_, clients) = line
        .split_once("  clients: ")
        .unwrap_or_else(|| panic!("missing clients column:\n{list}"));
    let entries: Vec<&str> = clients.split(", ").collect();
    assert_eq!(entries.len(), 1, "expected only pw-play client:\n{list}");
    assert!(
        entries[0] == "pw-play" || entries[0] == "pw-cat",
        "unexpected client name `{}`:\n{list}",
        entries[0]
    );

    // The run's playback into managed `e2e_tv` comes from another process and is not a client.
    let line = list
        .stdout
        .lines()
        .find(|l| l.starts_with("e2e_tv  "))
        .unwrap_or_else(|| panic!("missing e2e_tv line:\n{list}"));
    assert!(
        line.ends_with("  clients: -"),
        "running translation appeared as client of its output:\n{list}"
    );

    drop(player);
    lt.interrupt();
    lt.wait(10 * SECOND).expect_code(0);
}

/// The desktop's volume control of a virtual device must not starve what listens to it.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn the_volume_of_a_virtual_sink_does_not_change_what_is_captured() {
    let sb = sandbox();
    let audio = AudioServer::start(&sb);
    sb.lt(&["devices", "add-speaker", "e2e_in"])
        .run()
        .expect_code(0);
    sb.lt(&["devices", "add-mic", "e2e_mic"])
        .run()
        .expect_code(0);
    let wav = sb.path("tmp/tone.wav");
    Signal::new().tone(300.0, 2.0).write_wav(&wav);

    for (sink, captured) in [("e2e_in", "e2e_in"), ("e2e_mic_play", "e2e_mic")] {
        let level = |volume: &str, mute: &str| {
            audio.pactl(&["set-sink-volume", sink, volume]);
            audio.pactl(&["set-sink-mute", sink, mute]);
            let mut recorder = audio.record(captured);
            recorder.wait_linked(5 * SECOND);
            let mut player = audio.play(sink, &wav);
            let start = player.wait_linked(5 * SECOND);
            player.wait(10 * SECOND).expect_code(0);
            let recording = recorder.stop();
            let from = start + Duration::from_millis(400);
            let tone = recording.span(from, from + SECOND).unwrap();
            analysis::level(tone, RATE, 300.0)
        };
        let full = level("100%", "0");
        assert!(full > 0.0, "{sink}: nothing captured at full volume");
        for (volume, mute) in [("10%", "0"), ("100%", "1")] {
            let ratio = level(volume, mute) / full;
            assert!(
                (0.9..=1.1).contains(&ratio),
                "{sink} at {volume}, mute {mute}: captured at {ratio:.3} of the full level"
            );
        }
    }
}
