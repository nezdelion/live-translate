//! `lt config edit`: drafts that fail, are abandoned, or go stale.
//!
//! Editors are small scripts; one that must hold the draft open while the test does
//! something else tells the test it is open (a marker file) and waits for its go (another).

use std::time::Duration;

use lt_e2e::{AudioServer, Proc, Sandbox, wait_until};

use crate::{VIDEO_PROFILE, sandbox};

const SECOND: Duration = Duration::from_secs(1);

/// Text of a profile named `name` with one direction, for `cat >> "$1"`.
fn profile(name: &str) -> String {
    VIDEO_PROFILE.replace("name = \"video\"", &format!("name = \"{name}\""))
}

fn append(text: &str) -> String {
    format!("cat >> \"$1\" <<'EOF'\n{text}EOF")
}

fn draft_files(sb: &Sandbox) -> Vec<std::path::PathBuf> {
    sb.lt_files()
        .into_iter()
        .filter(|p| p.starts_with(sb.path("tmp")))
        .collect()
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn an_invalid_draft_lists_every_error_and_is_deleted_when_reopening_is_declined() {
    let sb = sandbox();
    let audio = AudioServer::start(&sb);
    sb.lt(&["devices", "add-speaker", "e2e_in"])
        .run()
        .expect_code(0);
    let before = sb.snapshot(&audio);
    // Two mistakes: a plain `ws://` endpoint off loopback and a profile with an unknown key.
    let bad_profile = profile("p").replace("key = \"paid\"", "key = \"nokey\"");
    let editor = sb.editor(&format!(
        "sed -i -e '/^\\[providers.gemini\\]$/,/^\\[/{{/^session_endpoint = /d}}' \
         -e 's|^\\[providers.gemini\\]$|&\\nsession_endpoint = \"ws://example.com/ws\"|' \"$1\"\n{}",
        append(&bad_profile)
    ));
    // Reopening is declined by an empty answer, then by "n".
    for answer in ["", "n\n"] {
        let done = sb
            .lt(&["config", "edit"])
            .env("EDITOR", &editor.display().to_string())
            .stdin(answer)
            .run();
        done.expect_code(1);
        for error in ["allowed only for localhost", "unknown key `nokey`"] {
            assert!(done.stderr.contains(error), "`{error}` missing:\n{done}");
        }
        assert!(done.stderr.contains("reopen the draft"), "{done}");
        assert_eq!(draft_files(&sb), Vec::<std::path::PathBuf>::new());
        assert_eq!(sb.snapshot(&audio), before, "config or graph changed");
    }
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn an_invalid_draft_reopened_and_fixed_is_saved() {
    let sb = sandbox();
    let marker = sb.path("second-round");
    // The first round saves a profile with an unknown key, the second round fixes it.
    let bad = profile("p").replace("key = \"paid\"", "key = \"nokey\"");
    let editor = sb.editor(&format!(
        "if [ -e '{m}' ]; then sed -i 's/nokey/paid/' \"$1\"; else touch '{m}'\n{}\nfi",
        append(&bad),
        m = marker.display()
    ));
    let done = sb
        .lt(&["config", "edit"])
        .env("EDITOR", &editor.display().to_string())
        .stdin("y\n")
        .run();
    done.expect_code(0);
    assert!(done.stderr.contains("unknown key `nokey`"), "{done}");
    assert!(done.stdout.contains("config saved"), "{done}");
    let config = std::fs::read_to_string(sb.path(lt_e2e::CONFIG)).unwrap();
    assert!(
        config.contains("name = \"p\"") && !config.contains("nokey"),
        "{config}"
    );
    assert_eq!(draft_files(&sb), Vec::<std::path::PathBuf>::new());
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn an_editor_closed_without_saving_changes_nothing_and_leaves_no_draft() {
    let sb = sandbox();
    let audio = AudioServer::start(&sb);
    sb.lt(&["devices", "add-speaker", "e2e_in"])
        .run()
        .expect_code(0);
    let before = sb.snapshot(&audio);
    // (editor body, exit code, text printed)
    let cases = [("true", 0, "no changes"), ("exit 1", 1, "error: editing")];
    for (body, code, printed) in cases {
        let done = sb.edit_config(body);
        done.expect_code(code);
        assert!(done.output().contains(printed), "`{body}`:\n{done}");
        assert_eq!(
            draft_files(&sb),
            Vec::<std::path::PathBuf>::new(),
            "`{body}`"
        );
        assert_eq!(sb.snapshot(&audio), before, "`{body}`");
    }
}

/// An editor script that tells the test its draft is open, waits for the test's go, then
/// runs `body`. Returns the script's path, the marker of "open" and the marker of "go".
fn held_editor(
    sb: &Sandbox,
    name: &str,
    body: &str,
) -> (String, std::path::PathBuf, std::path::PathBuf) {
    let (open, go) = (
        sb.path(&format!("{name}-open")),
        sb.path(&format!("{name}-go")),
    );
    let script = sb.editor(&format!(
        "touch '{}'\nwhile [ ! -e '{}' ]; do sleep 0.05; done\n{body}",
        open.display(),
        go.display()
    ));
    (script.display().to_string(), open, go)
}

fn wait_open(open: &std::path::Path) {
    wait_until("the editor to open the draft", 10 * SECOND, || {
        open.exists().then_some(())
    });
}

fn release(go: &std::path::Path) {
    std::fs::File::create(go).expect("go marker");
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn a_stale_draft_is_rejected_keeps_the_other_change_and_can_be_applied_again() {
    let sb = sandbox();
    let _audio = AudioServer::start(&sb);
    let (editor, open, go) = held_editor(&sb, "e", &append(&profile("p")));
    let mut edit: Proc = sb.lt(&["config", "edit"]).env("EDITOR", &editor).spawn();
    wait_open(&open);
    // Another process changes the config while the draft is open.
    sb.lt(&["devices", "add-speaker", "e2e_in"])
        .run()
        .expect_code(0);
    release(&go);
    let done = edit.wait(10 * SECOND);
    done.expect_code(1);
    assert!(
        done.stderr
            .contains("the config changed while you edited it"),
        "{done}"
    );
    // The draft is kept, inside the test's temp directory, and the device stays.
    let draft = done
        .stderr
        .lines()
        .find_map(|l| l.strip_prefix("your draft is kept at "))
        .unwrap_or_else(|| panic!("no draft path:\n{done}"));
    let draft = std::path::PathBuf::from(draft);
    assert!(draft.starts_with(sb.path("tmp")), "{}", draft.display());
    assert!(draft.is_file());
    let config = std::fs::read_to_string(sb.path(lt_e2e::CONFIG)).unwrap();
    assert!(config.contains("id = \"e2e_in\"") && !config.contains("name = \"p\""));
    // Its profile change goes through a fresh edit; both changes are then kept.
    let reuse = format!(
        "sed -n '/^\\[\\[profiles\\]\\]/,$p' '{}' >> \"$1\"",
        draft.display()
    );
    sb.edit_config(&reuse).expect_code(0);
    let config = std::fs::read_to_string(sb.path(lt_e2e::CONFIG)).unwrap();
    assert!(
        config.contains("id = \"e2e_in\"") && config.contains("name = \"p\""),
        "{config}"
    );
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn two_drafts_from_one_revision_one_applies_and_one_is_stale() {
    let sb = sandbox();
    let (editor_a, open_a, go_a) = held_editor(&sb, "a", &append(&profile("one")));
    let (editor_b, open_b, go_b) = held_editor(&sb, "b", &append(&profile("two")));
    let mut a = sb.lt(&["config", "edit"]).env("EDITOR", &editor_a).spawn();
    let mut b = sb.lt(&["config", "edit"]).env("EDITOR", &editor_b).spawn();
    wait_open(&open_a);
    wait_open(&open_b);
    release(&go_a);
    a.wait(10 * SECOND).expect_code(0);
    release(&go_b);
    let done = b.wait(10 * SECOND);
    done.expect_code(1);
    assert!(
        done.stderr
            .contains("the config changed while you edited it"),
        "{done}"
    );
    let config = std::fs::read_to_string(sb.path(lt_e2e::CONFIG)).unwrap();
    assert!(
        config.contains("name = \"one\"") && !config.contains("name = \"two\""),
        "{config}"
    );
}
