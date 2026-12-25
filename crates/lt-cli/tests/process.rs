//! The real `lt` binary in an empty environment: no config, no audio server, no
//! `XDG_RUNTIME_DIR`. Read-only commands work and write nothing.

use std::path::Path;
use std::process::{Command, Output};

fn lt(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lt"))
        .args(args)
        .env_clear()
        .env("HOME", home)
        .output()
        .unwrap()
}

#[test]
fn read_only_commands_run_anywhere_and_write_nothing() {
    let home = tempfile::tempdir().unwrap();

    let help = lt(home.path(), &["--help"]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: lt <COMMAND>"));

    let list = lt(home.path(), &["providers", "list"]);
    let out = String::from_utf8_lossy(&list.stdout);
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    assert!(out.starts_with("gemini  kind gemini-live  wss://"), "{out}");
    assert!(out.contains("gemini-4-live-translate"), "{out}");
    assert!(
        out.contains("$0.0053/min in, $0.0315/min out  available"),
        "{out}"
    );

    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn changes_fail_closed_without_a_runtime_dir() {
    let home = tempfile::tempdir().unwrap();
    let remove = lt(home.path(), &["profiles", "delete", "x"]);
    assert_eq!(remove.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&remove.stderr).contains("XDG_RUNTIME_DIR is not set"));
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}
