//! End-to-end test of `lt setup` on a fresh sandbox (listening and speech).

use std::time::Duration;

use lt_e2e::{AudioServer, Fake, Keyring, Script};

use crate::sandbox;

const SECOND: Duration = Duration::from_secs(1);

fn load_virtual_source(audio: &AudioServer, name: &str) {
    let backing = format!("{name}_backing");
    audio.load_null_sink(&backing);
    audio.pactl(&[
        "load-module",
        "module-remap-source",
        &format!("master={backing}.monitor"),
        &format!("source_name={name}"),
    ]);
    audio.wait_node(name, 5 * SECOND);
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn setup_creates_devices_and_main_profile_and_lt_run_reaches_waiting_for_sound() {
    let mut sb = sandbox();
    let _keyring = Keyring::start(&mut sb);
    let audio = AudioServer::start(&sb);
    let key = sb.dummy_key("free");
    let fake = Fake::start(Script::default().key("free", &key));

    audio.load_null_sink("e2e_headset");
    audio.pactl(&["set-default-sink", "e2e_headset"]);
    load_virtual_source(&audio, "e2e_mic");

    sb.set_endpoint(&fake.endpoint());
    sb.lt(&["keys", "approve", "free"]).run().expect_code(0);

    // tier=free, key value, my language=ru, speech=y, their language=en, start=n.
    let answers = format!("free\n{key}\nru\ny\nen\nn\n");
    let setup = sb.lt(&["setup"]).stdin(&answers).run();
    setup.expect_code(0);
    for expected in [
        "LT · App sound",
        "LT · Translated mic",
        "headphones",
        "untranslated voice",
    ] {
        assert!(
            setup.stdout.contains(expected),
            "`{expected}` missing:\n{setup}"
        );
    }

    let devices = sb.lt(&["devices", "list"]).run();
    devices.expect_code(0);
    for expected in [
        "lt_listen  speaker  \"LT · App sound\"  present, persistent",
        "lt_speak  mic  \"LT · Translated mic\"  present, persistent",
        "passthrough e2e_headset",
        "passthrough e2e_mic",
    ] {
        assert!(
            devices.stdout.contains(expected),
            "`{expected}` missing:\n{devices}"
        );
    }

    let main = sb.lt(&["profiles", "show", "main"]).run();
    main.expect_code(0);
    for expected in [
        "listen: lt_listen -> ru (key free)",
        "output: e2e_headset",
        "speak: e2e_mic -> en (key free)",
        "output: lt_speak",
    ] {
        assert!(
            main.stdout.contains(expected),
            "`{expected}` missing:\n{main}"
        );
    }

    let mut lt = sb.lt(&["run"]).spawn();
    lt.wait_for_line("running profile `main`", 10 * SECOND);
    lt.wait_for_line("listen waiting for sound", 10 * SECOND);
    lt.wait_for_line("speak waiting for sound", 10 * SECOND);
    lt.interrupt();
    lt.wait(10 * SECOND).expect_code(0);
}
