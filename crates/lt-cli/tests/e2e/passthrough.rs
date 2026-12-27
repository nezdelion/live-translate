//! End-to-end tests for audio passthrough (tasks 3.1, 3.2, 4.4, 5.2).

use std::time::Duration;

use lt_e2e::{AudioServer, Behavior, Fake, Script, Signal, StreamKind, mono, wait_until};

use crate::sandbox;

const SECOND: Duration = Duration::from_secs(1);

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn devices_list_without_passthrough_does_not_invoke_pactl() {
    let sb = sandbox();
    let _audio = AudioServer::start(&sb);
    let shim = sb.shim();
    let before = shim.count("list");
    let result = sb.lt(&["devices", "list"]).run();
    result.expect_code(0);
    assert_eq!(shim.count("list"), before, "devices list invoked pactl");
}

/// Loads a non-monitor source `<name>` backed by null sink `<name>_backing` so tests can
/// feed tones into a source via `audio.play("<name>_backing", ...)`.
fn load_virtual_source(audio: &AudioServer, name: &str) -> (u64, u64) {
    let backing = format!("{name}_backing");
    let sink_mod = audio.load_null_sink(&backing);
    let src_mod: u64 = audio
        .pactl(&[
            "load-module",
            "module-remap-source",
            &format!("master={backing}.monitor"),
            &format!("source_name={name}"),
        ])
        .trim()
        .parse()
        .expect("remap-source module index");
    audio.wait_node(name, 5 * SECOND);
    (sink_mod, src_mod)
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
#[allow(clippy::too_many_lines)]
fn platform_loopback_lifecycle_persistence_and_repair() {
    let sb = sandbox();
    let mut audio = AudioServer::start(&sb);
    audio.load_null_sink("e2e_hp");
    audio.load_null_sink("e2e_spare");
    audio.load_null_sink("e2e_other");

    // 1. Original reaches headphones with no run.
    sb.lt(&["devices", "add-speaker", "lt_listen", "--persist"])
        .run()
        .expect_code(0);
    sb.lt(&[
        "devices",
        "passthrough",
        "lt_listen",
        "e2e_hp",
        "--volume",
        "15",
    ])
    .run()
    .expect_code(0);
    wait_until("lt_listen loopback linked", 5 * SECOND, || {
        audio
            .sample_passthrough_streams("lt_listen")
            .iter()
            .any(|s| {
                s.kind == StreamKind::SinkInput && s.current_peers.iter().any(|p| p == "e2e_hp")
            })
            .then_some(())
    });
    let mut rec = audio.record("e2e_hp");
    rec.wait_linked(5 * SECOND);
    let wav = sb.path("tmp/orig.wav");
    Signal::new().tone(300.0, 2.0).write_wav(&wav);
    let mut player = audio.play("lt_listen", &wav);
    let t0 = player.wait_linked(5 * SECOND);
    player.wait(10 * SECOND).expect_code(0);
    let r = rec.stop();
    r.check_bands(
        t0 + Duration::from_millis(400),
        t0 + Duration::from_millis(1400),
        &[300.0],
        &[],
    )
    .unwrap();

    // Both sides carry the id by which the desktop leaves them out of its list of apps.
    let streams = audio.sample_passthrough_streams("lt_listen");
    assert_eq!(streams.len(), 2, "{streams:?}");
    for s in &streams {
        assert_eq!(
            s.properties.get("application.id").map(String::as_str),
            Some("org.PulseAudio.pavucontrol"),
            "{s:?}"
        );
    }

    // 2. Persistence across server restart at 100% (even if volume was lowered before restart).
    let si = audio
        .sample_passthrough_streams("lt_listen")
        .into_iter()
        .find(|s| s.kind == StreamKind::SinkInput)
        .unwrap();
    audio.pactl(&["set-sink-input-volume", &si.index.to_string(), "0.150000"]);
    let list_before = sb.lt(&["devices", "list"]).run();
    list_before.expect_code(0);
    assert!(
        list_before.stdout.contains("volume 15%"),
        "expected linear 15%, not Pulse's 53%:\n{list_before}"
    );
    audio.restart();
    audio.load_null_sink("e2e_hp");
    let after_restart = wait_until("persistent loopback back", 5 * SECOND, || {
        let s = audio.sample_passthrough_streams("lt_listen");
        s.into_iter().find(|x| {
            x.kind == StreamKind::SinkInput && x.current_peers.iter().any(|p| p == "e2e_hp")
        })
    });
    assert!(
        (after_restart.volume.unwrap() - 1.0).abs() < 0.005,
        "expected 100% after restart, got {:?}",
        after_restart.volume
    );

    // 3. Absent target plays nowhere (also after default change) and links when it appears.
    sb.lt(&["devices", "add-speaker", "lt_late"])
        .run()
        .expect_code(0);
    sb.lt(&["devices", "passthrough", "lt_late", "e2e_late_hp"])
        .run()
        .expect_code(0);
    audio.load_null_sink("e2e_spare2");
    audio.pactl(&["set-default-sink", "e2e_spare2"]);
    let list_wait = sb.lt(&["devices", "list"]).run();
    list_wait.expect_code(0);
    assert!(list_wait.stdout.contains("waiting"), "{list_wait}");

    let mut spare_rec = audio.record("e2e_spare2");
    spare_rec.wait_linked(5 * SECOND);
    let mut late_play = audio.play("lt_late", &wav);
    let tp = late_play.wait_linked(5 * SECOND);
    late_play.wait(10 * SECOND).expect_code(0);
    spare_rec
        .stop()
        .check_silent(
            tp + Duration::from_millis(200),
            tp + Duration::from_millis(1200),
        )
        .unwrap();

    // Now the target appears -> links without any `lt` command.
    audio.load_null_sink("e2e_late_hp");
    wait_until("late loopback linked", 5 * SECOND, || {
        audio
            .sample_passthrough_streams("lt_late")
            .iter()
            .any(|s| {
                s.kind == StreamKind::SinkInput
                    && s.current_peers.iter().any(|p| p == "e2e_late_hp")
            })
            .then_some(())
    });
    audio
        .check_passthrough_links("lt_late", &["lt_late", "e2e_late_hp"])
        .unwrap();

    // 4. Repair: duplicate unloaded, wrong target replaced, unloaded loopback recreated.
    let props = "live-translate.managed=lt_listen live-translate.role=passthrough node.linger=true node.dont-move=true node.dont-fallback=true state.restore-props=false";
    audio.pactl(&[
        "load-module",
        "module-loopback",
        "source=lt_listen.monitor",
        "sink=e2e_other",
        "latency_msec=30",
        &format!("sink_input_properties=\"{props}\""),
        &format!("source_output_properties=\"{props}\""),
    ]);
    // Repeating the passthrough command repairs the duplicate/wrong target.
    sb.lt(&["devices", "passthrough", "lt_listen", "e2e_hp"])
        .run()
        .expect_code(0);
    let repaired: Vec<_> = audio
        .sample_passthrough_streams("lt_listen")
        .into_iter()
        .filter(|s| s.kind == StreamKind::SinkInput)
        .collect();
    assert_eq!(repaired.len(), 1, "{repaired:?}");
    assert_eq!(repaired[0].current_peers, ["e2e_hp"]);

    // 5. Persistence off leaves nothing after restart.
    sb.lt(&["devices", "persist", "lt_listen", "off"])
        .run()
        .expect_code(0);
    audio.restart();
    assert!(audio.sample_passthrough_streams("lt_listen").is_empty());

    // 6. Orphan loopback listed and removable.
    let orphan_props = "live-translate.managed=orphan_dev live-translate.role=passthrough node.linger=true node.dont-move=true node.dont-fallback=true state.restore-props=false";
    audio.load_null_sink("e2e_hp");
    audio.pactl(&[
        "load-module",
        "module-loopback",
        "source=e2e_hp.monitor",
        "sink=e2e_hp",
        "latency_msec=30",
        &format!("sink_input_properties=\"{orphan_props}\""),
        &format!("source_output_properties=\"{orphan_props}\""),
    ]);
    let list_orphan = sb.lt(&["devices", "list"]).run();
    list_orphan.expect_code(0);
    assert!(list_orphan.stdout.contains("orphan_dev"), "{list_orphan}");
    sb.lt(&["devices", "remove", "orphan_dev"])
        .run()
        .expect_code(0);
    assert!(audio.sample_passthrough_streams("orphan_dev").is_empty());

    // 7. Partial removal: 2nd and 3rd unload fail on mic with passthrough, then retry succeeds.
    load_virtual_source(&audio, "e2e_mic");
    sb.lt(&["devices", "add-mic", "lt_mic"])
        .run()
        .expect_code(0);
    sb.lt(&["devices", "passthrough", "lt_mic", "e2e_mic"])
        .run()
        .expect_code(0);
    let shim = sb.shim();
    let base = shim.count("unload-module");
    shim.fail("unload-module", base + 2);
    sb.lt(&["devices", "remove", "lt_mic"]).run().expect_code(1);
    let base2 = shim.count("unload-module");
    shim.fail("unload-module", base2 + 2);
    sb.lt(&["devices", "remove", "lt_mic"]).run().expect_code(1);
    sb.lt(&["devices", "remove", "lt_mic"]).run().expect_code(0);
    assert!(audio.sample_passthrough_streams("lt_mic").is_empty());
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn platform_volume_ratios_on_both_kinds() {
    let sb = sandbox();
    let audio = AudioServer::start(&sb);
    audio.load_null_sink("e2e_hp");
    load_virtual_source(&audio, "e2e_mic_src");

    sb.lt(&["devices", "add-speaker", "lt_listen"])
        .run()
        .expect_code(0);
    sb.lt(&["devices", "passthrough", "lt_listen", "e2e_hp"])
        .run()
        .expect_code(0);
    sb.lt(&["devices", "add-mic", "lt_speak"])
        .run()
        .expect_code(0);
    sb.lt(&["devices", "passthrough", "lt_speak", "e2e_mic_src"])
        .run()
        .expect_code(0);

    let spk_si = wait_until("speaker loopback", 5 * SECOND, || {
        audio
            .sample_passthrough_streams("lt_listen")
            .into_iter()
            .find(|s| s.kind == StreamKind::SinkInput && !s.current_peers.is_empty())
    });
    let mic_si = wait_until("mic loopback", 5 * SECOND, || {
        audio
            .sample_passthrough_streams("lt_speak")
            .into_iter()
            .find(|s| s.kind == StreamKind::SinkInput && !s.current_peers.is_empty())
    });

    // Check amplitude ratios 1.0, 0.30, 0.15, 0.0 on speaker, verifying mic stream stays at 1.0.
    let wav = sb.path("tmp/long.wav");
    Signal::new().tone(440.0, 8.0).write_wav(&wav);
    let mut rec = audio.record("e2e_hp");
    rec.wait_linked(5 * SECOND);
    let mut player = audio.play("lt_listen", &wav);
    let start = player.wait_linked(5 * SECOND);
    let r0_from = start + Duration::from_millis(500);
    let r0_to = start + Duration::from_millis(1200);
    let ref_amp = rec
        .wait_recorded(r0_from, r0_to, 5 * SECOND)
        .reference_level(r0_from, r0_to, 440.0)
        .unwrap();

    for ratio in [0.30, 0.15, 0.0, 1.0] {
        audio.pactl(&[
            "set-sink-input-volume",
            &spk_si.index.to_string(),
            &format!("{ratio:.6}"),
        ]);
        let t = mono();
        let from = t + Duration::from_millis(350);
        let to = t + Duration::from_millis(950);
        rec.wait_recorded(from, to, 5 * SECOND)
            .check_ratio(from, to, 440.0, ref_amp, ratio)
            .unwrap_or_else(|e| panic!("speaker ratio {ratio}: {e}"));
    }
    player.wait(10 * SECOND).expect_code(0);
    rec.stop();

    // Mic stream was untouched (still 1.0).
    let mic_vol = audio
        .sample_passthrough_streams("lt_speak")
        .into_iter()
        .find(|s| s.kind == StreamKind::SinkInput)
        .unwrap()
        .volume
        .unwrap();
    assert!(
        (mic_vol - 1.0).abs() < 0.002,
        "mic volume changed: {mic_vol}"
    );

    // Check amplitude ratios on mic: 1.0, 0.15, 0.0.
    let mut mic_rec = audio.record("lt_speak");
    mic_rec.wait_linked(5 * SECOND);
    let mut mic_player = audio.play("e2e_mic_src_backing", &wav);
    let mstart = mic_player.wait_linked(5 * SECOND);
    let m0_from = mstart + Duration::from_millis(500);
    let m0_to = mstart + Duration::from_millis(1200);
    let mic_baseline = mic_rec
        .wait_recorded(m0_from, m0_to, 5 * SECOND)
        .reference_level(m0_from, m0_to, 440.0)
        .unwrap();

    for ratio in [0.15, 0.0, 1.0] {
        audio.pactl(&[
            "set-sink-input-volume",
            &mic_si.index.to_string(),
            &format!("{ratio:.6}"),
        ]);
        let t = mono();
        let from = t + Duration::from_millis(350);
        let to = t + Duration::from_millis(950);
        mic_rec
            .wait_recorded(from, to, 5 * SECOND)
            .check_ratio(from, to, 440.0, mic_baseline, ratio)
            .unwrap_or_else(|e| panic!("mic ratio {ratio}: {e}"));
    }
    mic_player.wait(10 * SECOND).expect_code(0);
    mic_rec.stop();
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn crash_restore_after_sigkill_and_no_restore_on_device_commands() {
    let mut sb = sandbox();
    let audio = AudioServer::start(&sb);
    audio.load_null_sink("e2e_hp");
    load_virtual_source(&audio, "e2e_mic_src");
    let key = sb.dummy_key("paid");
    sb.set_env("GEMINI_API_KEY", &key);
    let fake = Fake::start(Script::default().key("paid", &key));
    sb.set_endpoint(&fake.endpoint());
    sb.lt(&["keys", "approve", "paid"]).run().expect_code(0);

    sb.lt(&["devices", "add-speaker", "lt_listen"])
        .run()
        .expect_code(0);
    sb.lt(&["devices", "add-mic", "lt_speak"])
        .run()
        .expect_code(0);
    sb.lt(&[
        "devices",
        "passthrough",
        "lt_speak",
        "e2e_mic_src",
        "--volume",
        "0",
    ])
    .run()
    .expect_code(0);

    // Start a run controlling `lt_speak` (0%), then SIGKILL it.
    let mut crashed = sb
        .lt(&[
            "run",
            "--input",
            "e2e_mic_src",
            "--language",
            "en",
            "--key",
            "paid",
            "--output",
            "lt_speak",
        ])
        .spawn();
    crashed.wait_for_line("waiting for sound", 10 * SECOND);
    wait_until("lt_speak lowered to 0%", 5 * SECOND, || {
        audio
            .sample_passthrough_streams("lt_speak")
            .into_iter()
            .find(|s| s.kind == StreamKind::SinkInput)
            .and_then(|s| s.volume)
            .filter(|&v| v < 0.01)
    });
    let status = std::process::Command::new("/usr/bin/kill")
        .args(["-KILL", &crashed.pid().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let _ = crashed.wait(5 * SECOND);

    // `lt devices list` and failing `lt devices remove typo` change NO volume.
    let list = sb.lt(&["devices", "list"]).run();
    list.expect_code(0);
    assert!(list.stdout.contains("volume 0%"), "{list}");
    sb.lt(&["devices", "remove", "typo"]).run().expect_code(1);
    let vol_still_zero = audio
        .sample_passthrough_streams("lt_speak")
        .into_iter()
        .find(|s| s.kind == StreamKind::SinkInput)
        .unwrap()
        .volume
        .unwrap();
    assert!(vol_still_zero < 0.01, "volume changed: {vol_still_zero}");

    // Starting `lt run` on a profile that does NOT use `lt_speak` restores `lt_speak` to 100%.
    let mut other = sb
        .lt(&[
            "run",
            "--input",
            "lt_listen",
            "--language",
            "ru",
            "--key",
            "paid",
            "--output",
            "e2e_hp",
        ])
        .spawn();
    other.wait_for_line("waiting for sound", 10 * SECOND);
    wait_until("lt_speak restored to 100%", 5 * SECOND, || {
        audio
            .sample_passthrough_streams("lt_speak")
            .into_iter()
            .find(|s| s.kind == StreamKind::SinkInput)
            .and_then(|s| s.volume)
            .filter(|&v| (v - 1.0).abs() < 0.01)
    });
    other.interrupt();
    other.wait(10 * SECOND).expect_code(0);
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
#[allow(clippy::too_many_lines)]
fn duplex_passthrough_fallback_recovery_stop_flush_and_zero_volume() {
    let mut sb = sandbox();
    let audio = AudioServer::start(&sb);
    audio.load_null_sink("e2e_hp");
    load_virtual_source(&audio, "e2e_mic_src");

    let key_a = sb.dummy_key("paid");
    let key_b = sb.dummy_key("free");
    sb.set_env("GEMINI_API_KEY", &key_a);
    sb.set_env("GEMINI_API_KEY_FREE", &key_b);
    let fake = Fake::start(
        Script::default()
            .key("paid", &key_a)
            .key("free", &key_b)
            .session(|info| {
                if info.target == "ru" {
                    // Direction A: translate 15 frames (~1.5 s), then hold answers for 8 s.
                    Behavior::HoldAnswers {
                        after_frames: 15,
                        duration: Duration::from_secs(8),
                    }
                } else {
                    Behavior::Normal
                }
            }),
    );

    sb.lt(&["devices", "add-speaker", "lt_listen"])
        .run()
        .expect_code(0);
    sb.lt(&["devices", "add-mic", "lt_speak"])
        .run()
        .expect_code(0);
    sb.lt(&[
        "devices",
        "passthrough",
        "lt_listen",
        "e2e_hp",
        "--volume",
        "15",
    ])
    .run()
    .expect_code(0);
    sb.lt(&[
        "devices",
        "passthrough",
        "lt_speak",
        "e2e_mic_src",
        "--volume",
        "15",
    ])
    .run()
    .expect_code(0);
    sb.set_endpoint(&fake.endpoint());
    sb.lt(&["keys", "approve", "paid"]).run().expect_code(0);
    sb.lt(&["keys", "approve", "free"]).run().expect_code(0);

    let call_profile = r#"
[[profiles]]
name = "call"
[[profiles.directions]]
id = "call_in"
input = "lt_listen"
target_language = "ru"
key = "paid"
output = "e2e_hp"
[[profiles.directions]]
id = "call_out"
input = "e2e_mic_src"
target_language = "en"
key = "free"
output = "lt_speak"
"#;
    sb.edit_config(&format!("cat >> \"$1\" <<'EOF'\n{call_profile}EOF"))
        .expect_code(0);

    // Measure 100% references before starting the run.
    let wav_a = sb.path("tmp/a.wav");
    let wav_b = sb.path("tmp/b.wav");
    Signal::new().tone(300.0, 2.0).write_wav(&wav_a);
    Signal::new().tone(1500.0, 2.0).write_wav(&wav_b);
    let mut rec_hp = audio.record("e2e_hp");
    let mut rec_mic = audio.record("lt_speak");
    rec_hp.wait_linked(5 * SECOND);
    rec_mic.wait_linked(5 * SECOND);
    let mut pa = audio.play("lt_listen", &wav_a);
    let mut pb = audio.play("e2e_mic_src_backing", &wav_b);
    let ta0 = pa.wait_linked(5 * SECOND);
    let tb0 = pb.wait_linked(5 * SECOND);
    pa.wait(10 * SECOND).expect_code(0);
    pb.wait(10 * SECOND).expect_code(0);
    let ref_a = rec_hp
        .wait_recorded(
            ta0 + Duration::from_millis(400),
            ta0 + Duration::from_millis(1200),
            5 * SECOND,
        )
        .reference_level(
            ta0 + Duration::from_millis(400),
            ta0 + Duration::from_millis(1200),
            300.0,
        )
        .unwrap();
    let ref_b = rec_mic
        .wait_recorded(
            tb0 + Duration::from_millis(400),
            tb0 + Duration::from_millis(1200),
            5 * SECOND,
        )
        .reference_level(
            tb0 + Duration::from_millis(400),
            tb0 + Duration::from_millis(1200),
            1500.0,
        )
        .unwrap();

    // Start duplex run -> both drop to 15%.
    let mut lt = sb.lt(&["run", "call"]).spawn();
    lt.wait_for_line("call_in waiting for sound", 10 * SECOND);
    lt.wait_for_line("call_out waiting for sound", 10 * SECOND);
    wait_until("both passthroughs at 15%", 5 * SECOND, || {
        let va = audio
            .sample_passthrough_streams("lt_listen")
            .into_iter()
            .find(|s| s.kind == StreamKind::SinkInput)?
            .volume?;
        let vb = audio
            .sample_passthrough_streams("lt_speak")
            .into_iter()
            .find(|s| s.kind == StreamKind::SinkInput)?
            .volume?;
        ((va - 0.15).abs() < 0.01 && (vb - 0.15).abs() < 0.01).then_some(())
    });

    // Play continuous speech on both sides for 14 s:
    // - 0..1.5 s: both translating at 15%
    // - ~5.5..9.5 s: A lost translation -> lt_listen at 100%, lt_speak stays at 15%
    // - ~10..14 s: A recovers -> lt_listen back at 15%
    let speaker_long = sb.path("tmp/a_long.wav");
    let mic_long = sb.path("tmp/b_long.wav");
    Signal::new().tone(300.0, 14.0).write_wav(&speaker_long);
    Signal::new().tone(1500.0, 14.0).write_wav(&mic_long);
    let mut pa2 = audio.play("lt_listen", &speaker_long);
    let mut pb2 = audio.play("e2e_mic_src_backing", &mic_long);
    pa2.wait_linked(5 * SECOND);
    pb2.wait_linked(5 * SECOND);

    // Wait for A to fall back to 100% while B stays at 15%.
    wait_until("A falls back to 100%", 10 * SECOND, || {
        let va = audio
            .sample_passthrough_streams("lt_listen")
            .into_iter()
            .find(|s| s.kind == StreamKind::SinkInput)?
            .volume?;
        ((va - 1.0).abs() < 0.01).then_some(())
    });
    let t_fallback = mono();
    let vb_during = audio
        .sample_passthrough_streams("lt_speak")
        .into_iter()
        .find(|s| s.kind == StreamKind::SinkInput)
        .unwrap()
        .volume
        .unwrap();
    assert!((vb_during - 0.15).abs() < 0.01, "B changed: {vb_during}");
    rec_hp
        .wait_recorded(
            t_fallback + Duration::from_millis(200),
            t_fallback + Duration::from_millis(700),
            5 * SECOND,
        )
        .check_ratio(
            t_fallback + Duration::from_millis(200),
            t_fallback + Duration::from_millis(700),
            300.0,
            ref_a,
            1.0,
        )
        .unwrap();

    // Wait for A to recover back to 15% once answers resume.
    wait_until("A recovers to 15%", 12 * SECOND, || {
        let va = audio
            .sample_passthrough_streams("lt_listen")
            .into_iter()
            .find(|s| s.kind == StreamKind::SinkInput)?
            .volume?;
        ((va - 0.15).abs() < 0.01).then_some(())
    });

    // Stop while B is still playing: translation (880 Hz) leaves lt_speak within 200 ms,
    // while original (1500 Hz) stays and returns to 100%!
    let stopped_at = lt.interrupt();
    lt.wait(10 * SECOND).expect_code(0);
    let rec_b_after = rec_mic.wait_recorded(
        stopped_at + Duration::from_millis(250),
        stopped_at + Duration::from_millis(1000),
        5 * SECOND,
    );
    // 880 Hz translation tone is gone within 200 ms.
    rec_b_after
        .check_bands(
            stopped_at + Duration::from_millis(250),
            stopped_at + Duration::from_millis(750),
            &[],
            &[880.0],
        )
        .unwrap();
    // Original 1500 Hz returns to 100%.
    rec_b_after
        .check_ratio(
            stopped_at + Duration::from_millis(500),
            stopped_at + Duration::from_millis(1000),
            1500.0,
            ref_b,
            1.0,
        )
        .unwrap();

    let _ = pa2.wait(15 * SECOND);
    let _ = pb2.wait(15 * SECOND);
    rec_hp.stop();
    rec_mic.stop();

    // With mic original volume 0%: original is absent during translation and appears after stop.
    sb.lt(&[
        "devices",
        "passthrough",
        "lt_speak",
        "e2e_mic_src",
        "--volume",
        "0",
    ])
    .run()
    .expect_code(0);
    let mut rec_zero = audio.record("lt_speak");
    rec_zero.wait_linked(5 * SECOND);
    let mut lt2 = sb
        .lt(&[
            "run",
            "--input",
            "e2e_mic_src",
            "--language",
            "en",
            "--key",
            "free",
            "--output",
            "lt_speak",
        ])
        .spawn();
    lt2.wait_for_line("waiting for sound", 10 * SECOND);
    wait_until("lt_speak at 0%", 5 * SECOND, || {
        audio
            .sample_passthrough_streams("lt_speak")
            .into_iter()
            .find(|s| s.kind == StreamKind::SinkInput)?
            .volume
            .filter(|&v| v < 0.01)
    });
    let wav_z = sb.path("tmp/z.wav");
    Signal::new().tone(1500.0, 5.0).write_wav(&wav_z);
    let mut pz = audio.play("e2e_mic_src_backing", &wav_z);
    let tz = pz.wait_linked(5 * SECOND);
    rec_zero
        .wait_recorded(
            tz + Duration::from_millis(400),
            tz + Duration::from_millis(1000),
            5 * SECOND,
        )
        .check_ratio(
            tz + Duration::from_millis(400),
            tz + Duration::from_millis(1000),
            1500.0,
            ref_b,
            0.0,
        )
        .unwrap();
    let stop2 = lt2.interrupt();
    lt2.wait(10 * SECOND).expect_code(0);
    rec_zero
        .wait_recorded(
            stop2 + Duration::from_millis(500),
            stop2 + Duration::from_millis(1100),
            5 * SECOND,
        )
        .check_ratio(
            stop2 + Duration::from_millis(500),
            stop2 + Duration::from_millis(1100),
            1500.0,
            ref_b,
            1.0,
        )
        .unwrap();
    let _ = pz.wait(10 * SECOND);
    rec_zero.stop();
}
