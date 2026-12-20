//! Key values, `keys check`, endpoint approval and secret leaks.
//!
//! Tests here use a private keyring and the fake provider. The fake knows each dummy value by
//! a label, so a record says which value reached it ("matched key X"), never the value.

use std::path::{Path, PathBuf};
use std::time::Duration;

use lt_e2e::fake::{Behavior, DeadPort, Script};
use lt_e2e::{AudioServer, Done, Fake, Keyring, Sandbox, Signal};

use crate::{VIDEO_PROFILE, sandbox, video_with};

const SECOND: Duration = Duration::from_secs(1);

/// `lt keys add <name> --tier <tier> [extra...]` with `value` on stdin.
fn add_key(sb: &Sandbox, name: &str, tier: &str, value: &str, extra: &[&str]) {
    let mut args = vec!["keys", "add", name, "--tier", tier];
    args.extend(extra);
    sb.lt(&args)
        .stdin(&format!("{value}\n"))
        .run()
        .expect_code(0);
}

/// The line of `lt keys list` that starts with `name `.
#[track_caller]
fn list_line(sb: &Sandbox, name: &str) -> String {
    let list = sb.lt(&["keys", "list"]).run();
    list.expect_code(0);
    list.stdout
        .lines()
        .find(|l| l.starts_with(&format!("{name} ")))
        .unwrap_or_else(|| panic!("no line for key {name}:\n{list}"))
        .to_owned()
}

/// The part of a `keys list` line that is the same for every value: the length of the stored
/// value is checked against `value` and cut out.
#[track_caller]
fn without_length(sb: &Sandbox, line: &str, value: &str) -> String {
    let length = format!("stored ({} chars)", value.len());
    assert!(
        line.contains(&length),
        "`{length}` missing in `{}`",
        sb.mask(line)
    );
    line.replace(&length, "stored (N chars)")
}

/// The result lines of `keys check` (the tier notes below them are left out), in order.
pub(crate) fn check_lines(check: &Done) -> Vec<&str> {
    check
        .stdout
        .lines()
        .filter(|l| !l.starts_with(' '))
        .collect()
}

/// The result line of a default key that was not approved for the fake's endpoint.
fn not_approved(name: &str) -> String {
    format!(
        "{name}: key `{name}` is not approved for 127.0.0.1; approve it for the provider's new endpoints"
    )
}

/// Labels of the fake's sessions, in order.
fn labels(fake: &Fake) -> Vec<String> {
    fake.sessions()
        .iter()
        .map(|s| s.key.clone().unwrap_or_default())
        .collect()
}

/// Sets `rest_endpoint` of provider `gemini` through `lt config edit`.
fn set_rest_endpoint(sb: &Sandbox, url: &str) {
    sb.edit_config(&format!(
        "sed -i -e '/^\\[providers.gemini\\]$/,/^\\[/{{/^rest_endpoint = /d}}' \
         -e 's|^\\[providers.gemini\\]$|&\\nrest_endpoint = \"{url}\"|' \"$1\""
    ))
    .expect_code(0);
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn stored_value_is_used_and_replace_changes_only_the_value() {
    let mut sb = sandbox();
    let _keyring = Keyring::start(&mut sb);
    let (v1, env) = (sb.dummy_key("v1"), sb.dummy_key("env"));
    // The new value is longer on purpose: the length is part of the list line.
    let v2 = format!("{}-longer", sb.dummy_key("v2"));
    sb.mask_secret(&v2, "v2");
    let fake = Fake::start(
        Script::default()
            .key("v1", &v1)
            .key("v2", &v2)
            .key("env", &env),
    );
    let audio = adhoc_audio(&sb);
    add_key(&sb, "work", "free", &v1, &["--env", "W"]);
    sb.set_env("W", &env);
    sb.set_endpoint(&fake.endpoint());
    sb.lt(&["keys", "approve", "work"]).run().expect_code(0);
    let before = list_line(&sb, "work");
    assert!(
        before.contains("free") && before.contains("env_var W") && !before.contains("NOT APPROVED"),
        "{}",
        sb.mask(&before)
    );
    let before = without_length(&sb, &before, &v1);

    // The stored value wins over the environment variable: for the check and for a
    // translation.
    let check = sb.lt(&["keys", "check"]).run();
    check.expect_code(1);
    assert_eq!(
        check_lines(&check),
        [&not_approved("paid"), &not_approved("free"), "work: valid"]
    );
    assert_eq!(labels(&fake), ["v1"]);
    translate_once(&sb, &audio, &fake, "work", "v1").expect_code(0);

    // Replace: the value changes, tier, variable and approval stay.
    sb.lt(&["keys", "add", "work", "--replace"])
        .stdin(&format!("{v2}\n"))
        .run()
        .expect_code(0);
    let after = without_length(&sb, &list_line(&sb, "work"), &v2);
    assert_eq!(after, before, "replace changed the entry");
    let check = sb.lt(&["keys", "check"]).run();
    check.expect_code(1);
    assert_eq!(
        check_lines(&check),
        [&not_approved("paid"), &not_approved("free"), "work: valid"]
    );
    assert_eq!(labels(&fake).last().map(String::as_str), Some("v2"));
    translate_once(&sb, &audio, &fake, "work", "v2").expect_code(0);
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn key_without_a_value_fails_at_start_with_a_hint() {
    let mut sb = sandbox();
    let _keyring = Keyring::start(&mut sb);
    let (audio, fake) = video_with(&mut sb, Script::default(), VIDEO_PROFILE);
    // A key whose variable is unset and which has nothing stored.
    sb.lt(&[
        "keys",
        "add",
        "empty",
        "--tier",
        "free",
        "--env",
        "E2E_EMPTY",
    ])
    .stdin("\n")
    .run()
    .expect_code(0);
    sb.lt(&["keys", "approve", "empty"]).run().expect_code(0);
    let list = sb.lt(&["keys", "list"]).run();
    assert!(
        list.stdout.contains("empty ") && list.stdout.contains("no value"),
        "{list}"
    );
    let run = sb
        .lt(&[
            "run",
            "--input",
            "e2e_in",
            "--language",
            "ru",
            "--key",
            "empty",
            "--output",
            "e2e_out",
        ])
        .run();
    run.expect_code(1);
    assert!(
        run.stderr.contains("key `empty` has no value") && run.stderr.contains("E2E_EMPTY"),
        "the hint names the key and the variable:\n{run}"
    );
    assert!(fake.records().connections.is_empty(), "connected anyway");
    drop(audio);
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn two_tiers_sharing_one_value_warn() {
    let mut sb = sandbox();
    let value = sb.dummy_key("shared");
    sb.set_env("GEMINI_API_KEY", &value);
    sb.set_env("GEMINI_API_KEY_FREE", &value);
    let fake = Fake::start(Script::default().key("shared", &value));
    sb.set_endpoint(&fake.endpoint());
    for name in ["paid", "free"] {
        sb.lt(&["keys", "approve", name]).run().expect_code(0);
    }
    let check = sb.lt(&["keys", "check"]).run();
    check.expect_code(0);
    assert!(
        check.stderr.contains("warning:")
            && check.stderr.contains("`paid`")
            && check.stderr.contains("`free`")
            && check.stderr.contains("same key value"),
        "{check}"
    );
    // Different values: no warning.
    sb.set_env("GEMINI_API_KEY_FREE", &sb.dummy_key("other"));
    let check = sb.lt(&["keys", "check"]).run();
    assert!(!check.stderr.contains("same key value"), "{check}");
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn removal_is_refused_while_a_profile_uses_the_key() {
    let mut sb = sandbox();
    let (audio, _fake) = video_with(&mut sb, Script::default(), VIDEO_PROFILE);
    let refused = sb.lt(&["keys", "remove", "paid"]).run();
    refused.expect_code(1);
    assert!(
        refused
            .stderr
            .contains("key `paid` is used by profile `video`"),
        "{refused}"
    );
    assert!(list_line(&sb, "paid").contains("paid"), "key was removed");
    sb.lt(&["profiles", "delete", "video"]).run().expect_code(0);
    sb.lt(&["keys", "remove", "paid"]).run().expect_code(0);
    let list = sb.lt(&["keys", "list"]).run();
    assert!(!list.stdout.contains("paid "), "{list}");
    drop(audio);
}

/// What the fake does for a key of [`KINDS`]; `None` is a working key.
type Fault = Option<fn() -> Behavior>;

/// Keys of the mixed check: name, the line `keys check` prints for it, what the fake does.
const KINDS: &[(&str, &str, Fault)] = &[
    ("good", "good: valid", None),
    (
        "bad",
        "bad: invalid key: UNAUTHENTICATED: API key not valid. Please pass a valid API key.",
        Some(|| Behavior::RejectKey),
    ),
    (
        "denied",
        "denied: permission denied: PERMISSION_DENIED: The caller does not have permission",
        Some(|| Behavior::DenyPermission),
    ),
    (
        "badcfg",
        "badcfg: model or configuration error: closed by the service (1007): Request contains an invalid argument.",
        Some(|| Behavior::BadConfig),
    ),
    (
        "quota",
        "quota: quota exceeded: RESOURCE_EXHAUSTED: You exceeded your current quota",
        Some(|| Behavior::Quota),
    ),
];

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn check_prints_one_line_per_key_and_opens_no_connection_for_local_failures() {
    let mut sb = sandbox();
    let _keyring = Keyring::start(&mut sb);
    let values: Vec<(&str, String)> = KINDS
        .iter()
        .map(|(name, _, _)| (*name, sb.dummy_key(name)))
        .collect();
    let mut script = Script::default();
    for (name, value) in &values {
        script = script.key(name, value);
    }
    let fake = Fake::start(script.session(|s| {
        KINDS
            .iter()
            .find(|(name, _, _)| s.key.as_deref() == Some(*name))
            .and_then(|(_, _, behavior)| behavior.map(|b| b()))
            .unwrap_or(Behavior::Normal)
    }));
    for (name, value) in &values {
        add_key(&sb, name, "free", value, &[]);
    }
    // `stale` was added for the default endpoints; `empty` has nothing anywhere.
    add_key(&sb, "stale", "free", &sb.dummy_key("stale"), &[]);
    sb.lt(&[
        "keys",
        "add",
        "empty",
        "--tier",
        "free",
        "--env",
        "E2E_EMPTY",
    ])
    .stdin("\n")
    .run()
    .expect_code(0);
    sb.set_endpoint(&fake.endpoint());
    for name in KINDS.iter().map(|(name, _, _)| *name).chain(["empty"]) {
        sb.lt(&["keys", "approve", name]).run().expect_code(0);
    }

    let check = sb.lt(&["keys", "check"]).run();
    check.expect_code(1);
    // The exact result lines, one per key (the default keys have no approval here).
    let mut expected: Vec<String> = KINDS
        .iter()
        .map(|(_, line, _)| (*line).to_owned())
        .collect();
    expected.extend([
        "empty: key `empty` has no value: store one or set environment variable `E2E_EMPTY`"
            .to_owned(),
        not_approved("stale"),
        not_approved("paid"),
        not_approved("free"),
    ]);
    expected.sort();
    let mut printed: Vec<String> = check_lines(&check).into_iter().map(str::to_owned).collect();
    printed.sort();
    assert_eq!(printed, expected, "{check}");
    // A connection only for the keys that could be tried.
    let mut seen = labels(&fake);
    seen.sort();
    let mut wanted: Vec<_> = KINDS.iter().map(|(n, _, _)| (*n).to_owned()).collect();
    wanted.sort();
    assert_eq!(seen, wanted, "sessions of the check");
    assert_eq!(
        fake.records().connections.len(),
        KINDS.len(),
        "a connection for a key that failed locally"
    );
}

/// One provider error among valid keys still makes the check exit 1.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn a_single_provider_error_fails_the_check() {
    let mut sb = sandbox();
    let (paid, free) = (sb.dummy_key("paid"), sb.dummy_key("free"));
    sb.set_env("GEMINI_API_KEY", &paid);
    sb.set_env("GEMINI_API_KEY_FREE", &free);
    let fake = Fake::start(
        Script::default()
            .key("paid", &paid)
            .key("free", &free)
            .session(|s| {
                if s.key.as_deref() == Some("free") {
                    Behavior::RejectKey
                } else {
                    Behavior::Normal
                }
            }),
    );
    sb.set_endpoint(&fake.endpoint());
    for name in ["paid", "free"] {
        sb.lt(&["keys", "approve", name]).run().expect_code(0);
    }
    let check = sb.lt(&["keys", "check"]).run();
    check.expect_code(1);
    assert_eq!(
        check_lines(&check),
        [
            "paid: valid",
            "free: invalid key: UNAUTHENTICATED: API key not valid. Please pass a valid API key."
        ],
        "{check}"
    );
    assert_eq!(labels(&fake), ["paid", "free"]);
}

/// With a dummy value approved for an endpoint nothing answers at, `keys check` reports a
/// network error for the key, not "not approved".
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn check_reports_a_network_error_for_unreachable_endpoints() {
    // (does the endpoint belong to a closed local port, the reason the error gives)
    let rows = [
        (true, "Connection refused (os error 111)"),
        (false, "Network is unreachable (os error 101)"),
    ];
    for (closed_port, reason) in rows {
        // The sandbox first: its checks come before anything binds a port.
        let mut sb = sandbox();
        let dead = DeadPort::new();
        let endpoint = if closed_port {
            dead.endpoint()
        } else {
            "wss://192.0.2.1/ws".to_owned()
        };
        let value = sb.dummy_key("paid");
        sb.set_env("GEMINI_API_KEY", &value);
        sb.set_endpoint(&endpoint);
        sb.lt(&["keys", "approve", "paid"]).run().expect_code(0);
        let check = sb.lt(&["keys", "check"]).timeout(20 * SECOND).run();
        check.expect_code(1);
        let line = format!("paid: network or TLS error: cannot connect to {endpoint}: {reason}");
        assert_eq!(
            check_lines(&check).first().copied(),
            Some(line.as_str()),
            "{check}"
        );
        assert_eq!(check_lines(&check).len(), 2, "{check}");
    }
}

/// Sinks `e2e_in` and `e2e_out` for ad-hoc runs of keys `a` and `b` of the approval tests.
pub(crate) fn adhoc_audio(sb: &Sandbox) -> AudioServer {
    let audio = AudioServer::start(sb);
    sb.lt(&["devices", "add-speaker", "e2e_in"])
        .run()
        .expect_code(0);
    audio.load_null_sink("e2e_out");
    audio
}

/// Runs ad-hoc `key` (whose value the fake knows as `label`) through one short utterance,
/// until the fake has answered it, and stops the run.
pub(crate) fn translate_once(
    sb: &Sandbox,
    audio: &AudioServer,
    fake: &Fake,
    key: &str,
    label: &str,
) -> Done {
    let mut lt = adhoc(sb, key);
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    let wav = sb.path("tmp/stimulus.wav");
    Signal::new()
        .silence(0.5)
        .tone(300.0, 1.0)
        .silence(1.0)
        .write_wav(&wav);
    let mut player = audio.play("e2e_in", &wav);
    player.wait_linked(5 * SECOND);
    player.wait(10 * SECOND).expect_code(0);
    fake.wait("a session of the key that answers", 10 * SECOND, |r| {
        r.sessions
            .iter()
            .find(|s| s.key.as_deref() == Some(label) && !s.answers.is_empty())
            .map(|_| ())
    });
    lt.interrupt();
    lt.wait(10 * SECOND)
}

fn adhoc(sb: &Sandbox, key: &str) -> lt_e2e::Proc {
    sb.lt(&[
        "run",
        "--input",
        "e2e_in",
        "--language",
        "ru",
        "--key",
        key,
        "--output",
        "e2e_out",
    ])
    .spawn()
}

/// What changes the provider's endpoints: it names the change and applies it to the sandbox
/// (`fakes` are the old and the new fake).
type Change = fn(&Sandbox, &[Fake; 2]);

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn endpoint_change_blocks_every_key_until_each_is_approved() {
    let rows: [(&str, Change, usize); 2] = [
        (
            "session endpoint",
            |sb, fakes| sb.set_endpoint(&fakes[1].endpoint()),
            1,
        ),
        (
            "REST endpoint",
            |sb, _| set_rest_endpoint(sb, "https://proxy.example"),
            0,
        ),
    ];
    for (what, change, active) in rows {
        let mut sb = sandbox();
        let _keyring = Keyring::start(&mut sb);
        let (va, vb, vc) = (sb.dummy_key("a"), sb.dummy_key("b"), sb.dummy_key("c"));
        // The value `b` is replaced with differs from the old one.
        let vb2 = sb.dummy_key("b2");
        sb.set_env("E2E_C", &vc);
        let script = || {
            Script::default()
                .key("a", &va)
                .key("b", &vb)
                .key("b2", &vb2)
                .key("c", &vc)
        };
        let fakes = [Fake::start(script()), Fake::start(script())];
        let audio = adhoc_audio(&sb);
        add_key(&sb, "a", "free", &va, &[]);
        add_key(&sb, "b", "free", &vb, &[]);
        add_key(&sb, "c", "free", "", &["--env", "E2E_C"]);
        sb.set_endpoint(&fakes[0].endpoint());
        for name in ["a", "b", "c"] {
            sb.lt(&["keys", "approve", name]).run().expect_code(0);
            assert!(!list_line(&sb, name).contains("NOT APPROVED"));
        }

        change(&sb, &fakes);
        let connections = || fakes.each_ref().map(|f| f.records().connections.len());
        // A refused run neither starts nor reaches either fake: the value travels in the
        // upgrade request, so a connection would already be a leak.
        let refused = |name: &str, step: &str| {
            let counts = connections();
            let done = adhoc(&sb, name).wait(10 * SECOND);
            done.expect_code(1);
            assert!(
                done.stderr
                    .contains(&format!("key `{name}` is not approved for")),
                "{what}, {step}: {name}:\n{done}"
            );
            assert_eq!(
                connections(),
                counts,
                "{what}, {step}: {name} reached a fake"
            );
        };
        let all_blocked = |step: &str| {
            for name in ["a", "b", "c"] {
                assert!(
                    list_line(&sb, name).contains("NOT APPROVED"),
                    "{what}, {step}: {name} stays approved"
                );
                refused(name, step);
            }
        };
        all_blocked("after the change");
        // Neither a new value nor a config edit approves.
        sb.lt(&["keys", "add", "b", "--replace"])
            .stdin(&format!("{vb2}\n"))
            .run()
            .expect_code(0);
        all_blocked("after a replace");
        sb.edit_config(&format!("cat >> \"$1\" <<'EOF'\n{VIDEO_PROFILE}EOF"))
            .expect_code(0);
        all_blocked("after a config edit");

        // Approving `a` unblocks only `a`: it reaches the new endpoint with its own value.
        sb.lt(&["keys", "approve", "a"]).run().expect_code(0);
        assert!(!list_line(&sb, "a").contains("NOT APPROVED"), "{what}");
        for name in ["b", "c"] {
            assert!(list_line(&sb, name).contains("NOT APPROVED"), "{what}");
        }
        translate_once(&sb, &audio, &fakes[active], "a", "a").expect_code(0);
        let [first, second] = [0, 1].map(|i| fakes[i].records());
        let (active_records, other) = if active == 0 {
            (first, second)
        } else {
            (second, first)
        };
        assert!(
            active_records
                .connections
                .iter()
                .any(|c| c.key.as_deref() == Some("a") && c.upgraded),
            "{what}: no upgrade with a's value at the endpoint in use"
        );
        assert!(
            other.connections.is_empty(),
            "{what}: the other fake was reached"
        );
        for name in ["b", "c"] {
            refused(name, "after approving a");
        }
    }
}

/// Entries under `dir` (recursively) whose name, or for regular files content, contains
/// `needle`, not looking into `skip`. Symbolic links and special files are not followed or
/// read; any other failure to look fails the test. Paths are
/// shown through `mask`, so that a marker in a name is not printed by the diagnostics.
fn files_containing(
    dir: &Path,
    needle: &str,
    skip: &[&Path],
    mask: &dyn Fn(&str) -> String,
    found: &mut Vec<String>,
) {
    let shown = |path: &Path| mask(&path.display().to_string());
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", shown(dir)));
    for entry in entries {
        let entry = entry.unwrap_or_else(|e| panic!("{}: {e}", shown(dir)));
        let path = entry.path();
        if skip.iter().any(|s| path.starts_with(s)) {
            continue;
        }
        let kind = entry
            .file_type()
            .unwrap_or_else(|e| panic!("{}: {e}", shown(&path)));
        let contains = |bytes: &[u8]| bytes.windows(needle.len()).any(|w| w == needle.as_bytes());
        if contains(entry.file_name().as_encoded_bytes()) {
            found.push(shown(&path));
        }
        if kind.is_dir() {
            files_containing(&path, needle, skip, mask, found);
        } else if kind.is_file() {
            let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", shown(&path)));
            if contains(&bytes) {
                found.push(shown(&path));
            }
        }
    }
}

/// A key value in the name of a file or directory is found like one in a file, and the
/// diagnostics show the path without it.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn a_key_value_in_a_file_name_is_found_and_not_printed() {
    let sb = sandbox();
    let value = sb.dummy_key("named");
    let dir = sb.path("tmp/leak-dir");
    std::fs::create_dir_all(dir.join(format!("{value}-dir"))).unwrap();
    std::fs::write(dir.join(format!("{value}.log")), "no value inside").unwrap();
    std::os::unix::fs::symlink("other", dir.join(format!("{value}-link"))).unwrap();
    let _socket =
        std::os::unix::net::UnixListener::bind(dir.join(format!("{value}-socket"))).unwrap();
    std::fs::write(dir.join("other"), "no value inside").unwrap();
    let mut found = Vec::new();
    files_containing(&dir, &value, &[], &|t| sb.mask(t), &mut found);
    found.sort();
    assert_eq!(found.len(), 4, "found {} entries", found.len());
    for (index, path) in found.iter().enumerate() {
        assert!(
            !path.contains(&value) && path.contains("[key named]"),
            "entry {index} must contain [key named] and no key value"
        );
    }
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn key_values_never_reach_output_or_files() {
    let mut sb = sandbox();
    sb.set_env("RUST_LOG", "trace");
    let _keyring = Keyring::start(&mut sb);
    let (env, stored) = (sb.dummy_key("envkey"), sb.dummy_key("stored"));
    sb.set_env("E2E_LEAK_ENV", &env);
    let fake = Fake::start(
        Script::default()
            .key("envkey", &env)
            .key("stored", &stored)
            .session(|s| {
                if s.key.as_deref() == Some("stored") {
                    Behavior::EchoKey
                } else {
                    Behavior::Normal
                }
            }),
    );
    let audio = adhoc_audio(&sb);
    sb.lt(&[
        "keys",
        "add",
        "envkey",
        "--tier",
        "paid",
        "--env",
        "E2E_LEAK_ENV",
    ])
    .stdin("\n")
    .run()
    .expect_code(0);
    add_key(&sb, "stored", "free", &stored, &[]);
    sb.set_endpoint(&fake.endpoint());
    for name in ["envkey", "stored"] {
        sb.lt(&["keys", "approve", name]).run().expect_code(0);
    }
    // Every command's output is checked for the values as it ends (by the harness).
    sb.lt(&["keys", "list"]).run().expect_code(0);
    let check = sb.lt(&["keys", "check"]).run();
    check.expect_code(1);
    let mut printed: Vec<String> = check_lines(&check).into_iter().map(str::to_owned).collect();
    printed.sort();
    let expected = [
        "envkey: valid".to_owned(),
        not_approved("free"),
        not_approved("paid"),
        "stored: valid".to_owned(),
    ];
    assert_eq!(printed, expected, "{check}");
    assert_eq!(labels(&fake).len(), 2, "one session per key checked");

    let wav = sb.path("tmp/stimulus.wav");
    Signal::new()
        .silence(0.5)
        .tone(300.0, 1.0)
        .silence(1.0)
        .write_wav(&wav);
    // A run that works, with the env key.
    let mut lt = adhoc(&sb, "envkey");
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    let mut player = audio.play("e2e_in", &wav);
    player.wait_linked(5 * SECOND);
    player.wait(10 * SECOND).expect_code(0);
    fake.wait("the answer", 10 * SECOND, |r| {
        r.sessions
            .iter()
            .find(|s| s.key.as_deref() == Some("envkey") && !s.turns_completed().is_empty())
            .map(|_| ())
    });
    lt.interrupt();
    let done = lt.wait(10 * SECOND);
    done.expect_code(0);

    // A run whose provider echoes the key in a transcript and then in an error.
    let mut lt = adhoc(&sb, "stored");
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    let player = audio.play("e2e_in", &wav);
    player.wait_linked(5 * SECOND);
    let done = lt.wait(20 * SECOND);
    done.expect_code(1);
    assert!(
        done.stdout.contains("said: echo [redacted]"),
        "the transcript is shown with the key redacted:\n{done}"
    );
    let error = done
        .stderr
        .lines()
        .find(|l| l.contains("error:") && l.contains("API key not valid"))
        .unwrap_or_else(|| panic!("the error is shown:\n{done}"));
    assert!(error.contains("[redacted]"), "{done}");
    drop(player);

    // Files: the markers may only be in the keyring's own files.
    let keyring_files = [sb.path("keyring"), sb.path("data/keyrings")];
    let skip: Vec<&Path> = keyring_files.iter().map(PathBuf::as_path).collect();
    for value in [&env, &stored] {
        let mut found = Vec::new();
        files_containing(sb.root(), value, &skip, &|t| sb.mask(t), &mut found);
        assert!(found.is_empty(), "a key value is in files: {found:?}");
    }
}
