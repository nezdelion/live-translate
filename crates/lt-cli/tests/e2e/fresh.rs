//! Fresh install: `lt` on a sandbox without any config.
//!
//! Example of a plain command test: run `lt` to completion, check exit code and output,
//! then check which `lt` files exist.

use lt_e2e::fake::Script;
use lt_e2e::{AudioServer, Fake};

use crate::sandbox;

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn read_only_commands_work_and_create_no_file() {
    let sb = sandbox();
    let _audio = AudioServer::start(&sb);
    // (command, text its stdout must contain)
    let cases: &[(&[&str], &[&str])] = &[
        (&["providers", "list"], &["gemini  kind gemini-live"]),
        (&["profiles", "list"], &["no profiles yet"]),
        (
            &["keys", "list"],
            &["paid", "GEMINI_API_KEY", "free", "GEMINI_API_KEY_FREE"],
        ),
        (&["devices", "list"], &[]),
    ];
    for (args, expected) in cases {
        let done = sb.lt(args).run();
        done.expect_code(0);
        for text in *expected {
            assert!(done.stdout.contains(text), "`{text}` missing:\n{done}");
        }
    }
    assert_eq!(sb.lt_files(), Vec::<std::path::PathBuf>::new());
}

/// `keys check` on a sandbox with no key value: one line per default key, exit 1, and no
/// connection even to an endpoint the keys are approved for.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn keys_check_without_values_reports_no_value_and_connects_nowhere() {
    let sb = sandbox();
    let fake = Fake::start(Script::default());
    // (what to do first, what the check prints per key)
    let steps: &[(&str, bool)] = &[("default endpoints", false), ("the fake", true)];
    for (what, approve_for_fake) in steps {
        if *approve_for_fake {
            sb.set_endpoint(&fake.endpoint());
            for key in ["paid", "free"] {
                sb.lt(&["keys", "approve", key]).run().expect_code(0);
            }
        }
        let done = sb.lt(&["keys", "check"]).run();
        done.expect_code(1);
        for (key, var) in [("paid", "GEMINI_API_KEY"), ("free", "GEMINI_API_KEY_FREE")] {
            let line = done
                .stdout
                .lines()
                .find(|l| l.starts_with(&format!("{key}:")))
                .unwrap_or_else(|| panic!("{what}: no line for {key}:\n{done}"));
            assert!(line.contains("has no value"), "{what}: {line}\n{done}");
            assert!(line.contains(var), "{what}: {line}\n{done}");
        }
        assert!(fake.records().connections.is_empty(), "{what}: connected");
    }
}
