//! Independent directions in a three-direction profile: live language change and live disable.

use std::path::PathBuf;
use std::time::Duration;

use lt_e2e::fake::{Behavior, Script};
use lt_e2e::{Fake, FirstSignal, Input, Signal, mono, wait_until};

use crate::{MARKER, sandbox};

const SECOND: Duration = Duration::from_secs(1);

const HOME_PROFILE: &str = r#"
[[profiles]]
name = "home"
[[profiles.directions]]
id = "call_out"
input = "e2e_a"
target_language = "en"
key = "paid"
output = "out_a"
close_after_silence_s = 10
[[profiles.directions]]
id = "call_in"
input = "e2e_b"
target_language = "ru"
key = "paid"
output = "out_b"
close_after_silence_s = 10
[[profiles.directions]]
id = "tv"
input = "e2e_c"
target_language = "de"
key = "paid"
output = "out_c"
close_after_silence_s = 10
"#;

/// Child-process driver that runs an in-process `EngineHandle` inside the test's isolated
/// sandbox environment so live `update_profile` and `set_direction_enabled` calls run on the
/// active engine against real PipeWire and the fake provider.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn three_directions_driver() {
    let Some(cmd_dir) = std::env::var_os("LT_E2E_DIRECTIONS_CHILD") else {
        return;
    };
    let cmd_dir = PathBuf::from(cmd_dir);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let locations = lt_bootstrap::Locations::from_env().unwrap();
        let engine = lt_bootstrap::engine(&locations).unwrap();
        engine
            .start(lt_engine::api::StartRequest::Profile("home".into()))
            .await
            .unwrap();
        loop {
            let status = engine.status().await;
            if let Some(run) = status.run
                && run.directions.len() == 3
                && run
                    .directions
                    .iter()
                    .all(|d| d.state == lt_engine::api::DirectionState::Idle)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        println!("READY");

        let wait_file = |name: &str| {
            let path = cmd_dir.join(name);
            async move {
                while !path.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        };

        wait_file("lang").await;
        let mut prof = engine
            .profiles()
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.name == "home")
            .unwrap();
        let dir = prof.directions.iter_mut().find(|d| d.id == "tv").unwrap();
        dir.target_language = "fr".to_owned();
        engine.update_profile(prof).await.unwrap();
        println!("OK lang");

        wait_file("disable").await;
        engine
            .set_direction_enabled("home", "call_in", false)
            .await
            .unwrap();
        println!("OK disable");

        wait_file("stop").await;
        let _ = engine.stop().await;
        let _ = engine.shutdown().await;
        println!("OK stop");
    });
}

/// Three directions in one profile (`call_out`, `call_in`, `tv`):
/// - Changing `tv`'s target language restarts only `tv`, while `call_out` and `call_in` keep
///   playing their marked tone bursts without a gap > 200 ms.
/// - Disabling `call_in` silences `out_b` within 200 ms while `out_a` (`call_out`) keeps playing.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn three_directions_live_edit_and_disable() {
    let mut sb = sandbox();
    let audio = lt_e2e::AudioServer::start(&sb);
    let paid = sb.dummy_key("paid");
    sb.set_env("GEMINI_API_KEY", &paid);
    let script = Script::default().session(|_| Behavior::Burst {
        secs: 6.0,
        marker: Some(MARKER),
    });
    let fake = Fake::start(script.key("paid", &paid));
    for sink in ["e2e_a", "e2e_b", "e2e_c"] {
        sb.lt(&["devices", "add-speaker", sink])
            .run()
            .expect_code(0);
    }
    for sink in ["out_a", "out_b", "out_c"] {
        audio.load_null_sink(sink);
    }
    sb.set_endpoint(&fake.endpoint());
    sb.lt(&["keys", "approve", "paid"]).run().expect_code(0);
    sb.edit_config(&format!("cat >> \"$1\" <<'EOF'\n{HOME_PROFILE}EOF"))
        .expect_code(0);

    let mut out_a = audio.record("out_a");
    let mut out_b = audio.record("out_b");
    out_a.wait_linked(5 * SECOND);
    out_b.wait_linked(5 * SECOND);

    let cmd_dir = sb.path("tmp/cmds");
    std::fs::create_dir_all(&cmd_dir).unwrap();
    let mut cmd = sb.command(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "directions::three_directions_driver",
        "--ignored",
        "--nocapture",
    ])
    .env("LT_E2E_DIRECTIONS_CHILD", &cmd_dir);
    let mut driver = sb.spawn("driver", cmd, FirstSignal::Terminate, Input::Null);
    driver.wait_for_line("READY", 15 * SECOND);

    let wav = |name: &str, freq: f64| {
        let path = sb.path(&format!("tmp/{name}.wav"));
        Signal::new()
            .silence(0.3)
            .tone(freq, 0.8)
            .silence(0.5)
            .write_wav(&path);
        path
    };
    let a = wav("a", 300.0);
    let b = wav("b", 500.0);
    let c = wav("c", 700.0);

    // Start 6 s marked bursts on `call_out` (`out_a`), `call_in` (`out_b`), and `tv` (`out_c`).
    let mut pa = audio.play("e2e_a", &a);
    let mut pb = audio.play("e2e_b", &b);
    let mut pc = audio.play("e2e_c", &c);
    pa.wait_linked(5 * SECOND);
    pb.wait_linked(5 * SECOND);
    pc.wait_linked(5 * SECOND);
    pa.wait(10 * SECOND).expect_code(0);
    pb.wait(10 * SECOND).expect_code(0);
    pc.wait(10 * SECOND).expect_code(0);

    let _ = crate::wait_marker_audible(&out_a, 10 * SECOND);
    let _ = crate::wait_marker_audible(&out_b, 10 * SECOND);

    // 1. Change `tv`'s target language from `de` to `fr` while `out_a` and `out_b` play.
    let lang_at = mono();
    std::fs::write(cmd_dir.join("lang"), "").unwrap();
    driver.wait_for_line("OK lang", 10 * SECOND);

    // Trigger `tv` again and verify the fake gets a new session with target `fr`.
    let mut pc2 = audio.play("e2e_c", &c);
    pc2.wait_linked(5 * SECOND);
    pc2.wait(10 * SECOND).expect_code(0);
    wait_until("tv session with target fr", 10 * SECOND, || {
        fake.sessions()
            .into_iter()
            .any(|s| s.target == "fr")
            .then_some(())
    });

    // 2. Disable `call_in` while `out_a` and `out_b` are still playing their 6 s bursts.
    let disable_at = mono();
    std::fs::write(cmd_dir.join("disable"), "").unwrap();
    driver.wait_for_line("OK disable", 10 * SECOND);

    let ms = Duration::from_millis;
    out_a.wait_recorded(lang_at - ms(200), disable_at + ms(800), 5 * SECOND);
    out_b.wait_recorded(lang_at - ms(200), disable_at + ms(800), 5 * SECOND);
    let rec_a = out_a.stop();
    let rec_b = out_b.stop();

    // `call_out` (`out_a`) played continuously across both the language change of `tv` and the
    // disabling of `call_in` (no gap > 200 ms).
    let mut t = lang_at - ms(150);
    while t + ms(150) <= disable_at + ms(700) {
        rec_a
            .check_bands(t, t + ms(150), &[MARKER], &[])
            .unwrap_or_else(|e| panic!("call_out had a gap across live edit/disable: {e}"));
        t += ms(150);
    }

    // `call_in` (`out_b`) played continuously across `tv`'s language change, then went silent
    // within 200 ms of being disabled.
    let mut t = lang_at - ms(150);
    while t + ms(150) <= disable_at - ms(50) {
        rec_b
            .check_bands(t, t + ms(150), &[MARKER], &[])
            .unwrap_or_else(|e| panic!("call_in had a gap during tv language change: {e}"));
        t += ms(150);
    }
    rec_b
        .check_silent(disable_at + ms(250), disable_at + ms(750))
        .unwrap_or_else(|e| panic!("call_in did not stop playing after disable: {e}"));

    std::fs::write(cmd_dir.join("stop"), "").unwrap();
    driver.wait_for_line("OK stop", 10 * SECOND);
    driver.wait(10 * SECOND).expect_code(0);
}
