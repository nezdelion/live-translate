//! Repeated commands: each mutating command run twice with the same parameters.
//!
//! Example of a table test. Each row starts from a fresh sandbox brought to its start state,
//! runs the command twice and gives, per call, everything expected of it: exit code, output,
//! which of `lt`'s files (config, key bindings, persistence) change and what their new text
//! contains (every other file keeps its bytes; a text starting with `!` must be absent), and
//! the graph's endpoints afterwards. A row needing a special invocation (stdin, an editor,
//! variables, a keyring) says so in its fields.
//!
//! `ROWS` holds the commands whose repeat is settled by the core specs; `REMOVALS` the
//! removals, where the second call of an unknown entry must fail (or, with `--if-exists`,
//! succeed) per core `virtual-devices`, `api-keys` and `profiles`. Rows run one after the
//! other and all failures are reported together.

use std::fmt::Write as _;

use std::time::Duration;

use lt_e2e::{AudioServer, Done, Keyring, Sandbox, Snapshot};

use crate::{VIDEO_PROFILE, sandbox};

/// What a call prints.
enum Output {
    /// Nothing on stdout or stderr.
    Nothing,
    /// Nothing on stdout; stderr contains this text.
    Error(&'static str),
    /// Nothing on stderr; stdout contains this text.
    Says(&'static str),
    /// Stdout or stderr contains this text.
    Mentions(&'static str),
}

/// One of `lt`'s files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum File {
    Config,
    Bindings,
    Persistence,
}

impl File {
    const ALL: [File; 3] = [File::Config, File::Bindings, File::Persistence];

    fn bytes(self, snapshot: &Snapshot) -> Option<&Vec<u8>> {
        match self {
            File::Config => snapshot.config.as_ref(),
            File::Bindings => snapshot.bindings.as_ref(),
            File::Persistence => snapshot.persistence.as_ref(),
        }
    }
}

/// Expected result of one call.
struct Expect {
    code: i32,
    output: Output,
    /// Files whose bytes change, each with texts its new content contains (a text starting
    /// with `!` must be absent from it).
    changed: &'static [(File, &'static str)],
    /// Audio sinks and sources in the graph afterwards, sorted, duplicates kept.
    endpoints: &'static [&'static str],
}

/// The audio server's own placeholder sink, the only endpoint while nothing else exists.
const IDLE: &[&str] = &["auto_null"];

impl Expect {
    /// Success, nothing printed, nothing changed, only the placeholder sink in the graph.
    const OK: Expect = Expect {
        code: 0,
        output: Output::Nothing,
        changed: &[],
        endpoints: IDLE,
    };
}

/// What `lt` reads from its input.
enum Stdin {
    Null,
    Text(&'static str),
    /// Open and empty: the call must not wait for a value.
    Open,
}

/// A command run twice from a start state.
struct Row {
    /// Brings a fresh sandbox to the start state.
    start: fn(&Sandbox),
    args: &'static [&'static str],
    /// Input of the first and of the second call.
    stdin: [Stdin; 2],
    /// For `lt config edit`: the body of the editor script, which edits the draft in `"$1"`.
    editor: Option<&'static str>,
    /// Variables for every `lt` of the row (dummy key values and names).
    env: &'static [(&'static str, &'static str)],
    /// The row stores a key: a private secret store runs.
    keyring: bool,
    first: Expect,
    second: Expect,
}

impl Row {
    const BASE: Row = Row {
        start: |_| {},
        args: &[],
        stdin: [Stdin::Null, Stdin::Null],
        editor: None,
        env: &[],
        keyring: false,
        first: Expect::OK,
        second: Expect::OK,
    };
}

fn add_sink(sb: &Sandbox) {
    sb.lt(&["devices", "add-speaker", "e2e_in"])
        .run()
        .expect_code(0);
}

fn add_persistent_sink(sb: &Sandbox) {
    sb.lt(&["devices", "add-speaker", "e2e_in", "--persist"])
        .run()
        .expect_code(0);
}

/// A device whose config entry is gone while its endpoint stays: an orphan.
fn orphan(sb: &Sandbox) {
    add_sink(sb);
    forget_device(sb, "e2e_in");
}

/// Removes the config section of device `id` and leaves its endpoints in the graph.
pub(crate) fn forget_device(sb: &Sandbox, id: &str) {
    let path = sb.path(lt_e2e::CONFIG);
    let config = std::fs::read_to_string(&path).expect("config");
    let mut blocks: Vec<String> = Vec::new();
    for line in config.lines() {
        if line.starts_with('[') || blocks.is_empty() {
            blocks.push(String::new());
        }
        let block = blocks.last_mut().unwrap();
        block.push_str(line);
        block.push('\n');
    }
    let device = format!("id = \"{id}\"\n");
    blocks.retain(|b| !(b.starts_with("[[devices]]") && b.contains(&device)));
    std::fs::write(&path, blocks.concat()).expect("config without the device");
}

/// The default key `paid` is blocked: the provider's endpoint changed.
fn endpoint_changed(sb: &Sandbox) {
    sb.set_endpoint("ws://127.0.0.1:9/ws");
}

fn video_profile(sb: &Sandbox) {
    sb.edit_config(&append(VIDEO_PROFILE)).expect_code(0);
}

/// Editor body that appends `text` to the draft.
fn append(text: &str) -> String {
    format!("cat >> \"$1\" <<'EOF'\n{text}EOF")
}

fn env_key(sb: &Sandbox) {
    sb.lt(&[
        "keys",
        "add",
        "e2e_env",
        "--tier",
        "paid",
        "--env",
        "E2E_ENV_KEY",
    ])
    .env(ENV[0].0, ENV[0].1)
    .stdin("\n")
    .run()
    .expect_code(0);
}

const ENV: &[(&str, &str)] = &[("E2E_ENV_KEY", "e2e-dummy-row-value")];
const VIDEO_APPEND: &str = "cat >> \"$1\" <<'EOF'\n\
[[profiles]]\nname = \"video\"\n[[profiles.directions]]\nid = \"tv\"\ninput = \"e2e_in\"\ntarget_language = \"ru\"\nkey = \"paid\"\nEOF";

const ROWS: &[Row] = &[
    Row {
        args: &["devices", "add-speaker", "e2e_in"],
        first: Expect {
            // A device that is not persistent leaves the persistence file without modules.
            changed: &[
                (File::Config, "id = \"e2e_in\""),
                (File::Persistence, "pulse.cmd = [\n]"),
            ],
            endpoints: &["e2e_in"],
            ..Expect::OK
        },
        // Fails naming the device; the graph keeps exactly one `e2e_in`.
        second: Expect {
            code: 1,
            output: Output::Error("device `e2e_in` already exists"),
            endpoints: &["e2e_in"],
            ..Expect::OK
        },
        ..Row::BASE
    },
    Row {
        args: &["devices", "add-mic", "vm", "--description", "Virtual Mic"],
        first: Expect {
            changed: &[
                (File::Config, "id = \"vm\""),
                (File::Persistence, "pulse.cmd = [\n]"),
            ],
            endpoints: &["vm", "vm_play"],
            ..Expect::OK
        },
        second: Expect {
            code: 1,
            output: Output::Error("device `vm` already exists"),
            endpoints: &["vm", "vm_play"],
            ..Expect::OK
        },
        ..Row::BASE
    },
    Row {
        start: add_sink,
        args: &["devices", "persist", "e2e_in", "on"],
        first: Expect {
            changed: &[
                (File::Config, "persist = true"),
                (File::Persistence, "sink_name=e2e_in"),
            ],
            endpoints: &["e2e_in"],
            ..Expect::OK
        },
        second: Expect {
            endpoints: &["e2e_in"],
            ..Expect::OK
        },
        ..Row::BASE
    },
    Row {
        start: add_persistent_sink,
        args: &["devices", "persist", "e2e_in", "off"],
        first: Expect {
            changed: &[
                (File::Config, "!persist = true"),
                (File::Persistence, "!sink_name=e2e_in"),
            ],
            endpoints: &["e2e_in"],
            ..Expect::OK
        },
        second: Expect {
            endpoints: &["e2e_in"],
            ..Expect::OK
        },
        ..Row::BASE
    },
    Row {
        start: add_sink,
        args: &["devices", "reconcile"],
        first: Expect {
            output: Output::Says("persistence file updated"),
            endpoints: &["e2e_in"],
            ..Expect::OK
        },
        second: Expect {
            output: Output::Says("persistence file updated"),
            endpoints: &["e2e_in"],
            ..Expect::OK
        },
        ..Row::BASE
    },
    Row {
        args: &[
            "keys",
            "add",
            "e2e_env",
            "--tier",
            "paid",
            "--env",
            "E2E_ENV_KEY",
        ],
        stdin: [Stdin::Text("\n"), Stdin::Null],
        env: ENV,
        first: Expect {
            changed: &[(File::Config, "e2e_env"), (File::Bindings, "e2e_env")],
            ..Expect::OK
        },
        second: Expect {
            code: 1,
            output: Output::Error("key `e2e_env` already exists"),
            ..Expect::OK
        },
        ..Row::BASE
    },
    // The second call must not wait for a value on the open, empty stdin.
    Row {
        args: &["keys", "add", "work", "--tier", "free"],
        stdin: [Stdin::Text("e2e-dummy-row-stored\n"), Stdin::Open],
        keyring: true,
        first: Expect {
            changed: &[(File::Config, "work"), (File::Bindings, "secret_id")],
            ..Expect::OK
        },
        second: Expect {
            code: 1,
            output: Output::Error("key `work` already exists"),
            ..Expect::OK
        },
        ..Row::BASE
    },
    Row {
        start: endpoint_changed,
        args: &["keys", "approve", "paid"],
        first: Expect {
            changed: &[(File::Bindings, "127.0.0.1")],
            ..Expect::OK
        },
        second: Expect::OK,
        ..Row::BASE
    },
    Row {
        args: &["keys", "set-env", "paid", "MY_PAID_KEY"],
        first: Expect {
            changed: &[(File::Config, "MY_PAID_KEY")],
            ..Expect::OK
        },
        second: Expect::OK,
        ..Row::BASE
    },
    Row {
        start: |sb| {
            sb.lt(&["keys", "set-env", "paid", "MY_PAID_KEY"])
                .run()
                .expect_code(0);
        },
        args: &["keys", "set-env", "paid", "--none"],
        first: Expect {
            changed: &[(File::Config, "!MY_PAID_KEY")],
            ..Expect::OK
        },
        second: Expect::OK,
        ..Row::BASE
    },
    Row {
        args: &["config", "edit"],
        editor: Some(VIDEO_APPEND),
        first: Expect {
            output: Output::Says("config saved"),
            changed: &[(File::Config, "name = \"video\"")],
            ..Expect::OK
        },
        second: Expect {
            code: 1,
            output: Output::Error("profiles.video: duplicate profile name"),
            ..Expect::OK
        },
        ..Row::BASE
    },
    Row {
        args: &["config", "edit"],
        editor: Some("true"),
        first: Expect {
            output: Output::Says("no changes"),
            ..Expect::OK
        },
        second: Expect {
            output: Output::Says("no changes"),
            ..Expect::OK
        },
        ..Row::BASE
    },
    Row {
        start: video_profile,
        args: &["profiles", "rename", "video", "film"],
        first: Expect {
            changed: &[(File::Config, "name = \"film\"")],
            ..Expect::OK
        },
        second: Expect {
            code: 1,
            // The new name is taken, which `lt` checks first.
            output: Output::Error("profile `film` already exists"),
            ..Expect::OK
        },
        ..Row::BASE
    },
];

/// Removing twice. The second call finds nothing: it fails naming the id, and with
/// `--if-exists` it succeeds, in both cases changing nothing.
const REMOVALS: &[Row] = &[
    Row {
        start: add_sink,
        args: &["devices", "remove", "e2e_in"],
        first: Expect {
            changed: &[(File::Config, "!id = \"e2e_in\"")],
            ..Expect::OK
        },
        second: Expect {
            code: 1,
            output: Output::Error("e2e_in"),
            ..Expect::OK
        },
        ..Row::BASE
    },
    Row {
        start: add_sink,
        args: &["devices", "remove", "e2e_in", "--if-exists"],
        first: Expect {
            changed: &[(File::Config, "!id = \"e2e_in\"")],
            ..Expect::OK
        },
        second: Expect {
            output: Output::Mentions("nothing to remove"),
            ..Expect::OK
        },
        ..Row::BASE
    },
    // A leftover module of this app, no longer in the config, is removed with exit 0.
    Row {
        start: orphan,
        args: &["devices", "remove", "e2e_in"],
        first: Expect::OK,
        second: Expect {
            code: 1,
            output: Output::Error("e2e_in"),
            ..Expect::OK
        },
        ..Row::BASE
    },
    Row {
        start: orphan,
        args: &["devices", "remove", "e2e_in", "--if-exists"],
        first: Expect::OK,
        second: Expect {
            output: Output::Mentions("nothing to remove"),
            ..Expect::OK
        },
        ..Row::BASE
    },
    Row {
        start: env_key,
        args: &["keys", "remove", "e2e_env"],
        first: Expect {
            changed: &[
                (File::Config, "!e2e_env"),
                (File::Bindings, "bindings = []"),
            ],
            ..Expect::OK
        },
        second: Expect {
            code: 1,
            output: Output::Error("e2e_env"),
            ..Expect::OK
        },
        ..Row::BASE
    },
    Row {
        start: env_key,
        args: &["keys", "remove", "e2e_env", "--if-exists"],
        first: Expect {
            changed: &[
                (File::Config, "!e2e_env"),
                (File::Bindings, "bindings = []"),
            ],
            ..Expect::OK
        },
        second: Expect {
            output: Output::Says("nothing to remove"),
            ..Expect::OK
        },
        ..Row::BASE
    },
    Row {
        start: video_profile,
        args: &["profiles", "delete", "video"],
        first: Expect {
            changed: &[(File::Config, "!name = \"video\"")],
            ..Expect::OK
        },
        second: Expect {
            code: 1,
            output: Output::Error("video"),
            ..Expect::OK
        },
        ..Row::BASE
    },
    Row {
        start: video_profile,
        args: &["profiles", "delete", "video", "--if-exists"],
        first: Expect {
            changed: &[(File::Config, "!name = \"video\"")],
            ..Expect::OK
        },
        second: Expect {
            output: Output::Says("nothing to remove"),
            ..Expect::OK
        },
        ..Row::BASE
    },
];

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn mutating_commands_twice() {
    run_rows(ROWS);
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn removing_twice() {
    run_rows(REMOVALS);
}

/// Runs every row on its own sandbox; fails with all the problems found.
fn run_rows(rows: &[Row]) {
    let mut problems = Vec::new();
    for row in rows {
        if let Err(problem) = run_row(row) {
            problems.push(problem);
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}

fn run_row(row: &Row) -> Result<(), String> {
    let mut sb = sandbox();
    let _keyring = row.keyring.then(|| Keyring::start(&mut sb));
    for (name, value) in row.env {
        sb.set_env(name, value);
        sb.mask_secret(value, name);
    }
    for stdin in &row.stdin {
        if let Stdin::Text(text) = stdin {
            sb.mask_secret(text.trim_end(), "stdin value");
        }
    }
    let audio = AudioServer::start(&sb);
    (row.start)(&sb);
    let mut before = sb.snapshot(&audio);
    for ((call, expect), stdin) in [("first", &row.first), ("second", &row.second)]
        .into_iter()
        .zip(&row.stdin)
    {
        let mut cmd = sb.lt(row.args).timeout(Duration::from_secs(10));
        if let Some(body) = row.editor {
            cmd = cmd.env("EDITOR", &sb.editor(body).display().to_string());
        }
        cmd = match stdin {
            Stdin::Null => cmd,
            Stdin::Text(text) => cmd.stdin(text),
            Stdin::Open => cmd.stdin_open(),
        };
        let done = cmd.run();
        let after = sb.snapshot(&audio);
        if let Err(problem) = check(expect, &done, &before, &after) {
            return Err(sb.mask(&format!(
                "{:?}, {call} call: {problem}\n{done}\nchanges:\n{}",
                row.args,
                diff(&sb, &before, &after)
            )));
        }
        before = after;
    }
    Ok(())
}

/// Checks one call against its expectation.
fn check(expect: &Expect, done: &Done, before: &Snapshot, after: &Snapshot) -> Result<(), String> {
    if done.code != Some(expect.code) {
        return Err(format!(
            "exit code {:?}, expected {}",
            done.code, expect.code
        ));
    }
    let printed_ok = match expect.output {
        Output::Nothing => done.output().is_empty(),
        Output::Error(text) => done.stdout.is_empty() && done.stderr.contains(text),
        Output::Says(text) => done.stderr.is_empty() && done.stdout.contains(text),
        Output::Mentions(text) => done.output().contains(text),
    };
    if !printed_ok {
        return Err("unexpected output".to_owned());
    }
    for file in File::ALL {
        let (old, new) = (file.bytes(before), file.bytes(after));
        let expected: Vec<_> = expect.changed.iter().filter(|(f, _)| *f == file).collect();
        if expected.is_empty() && old != new {
            return Err(format!("{file:?} changed"));
        }
        if !expected.is_empty() && old == new {
            return Err(format!("{file:?} did not change"));
        }
        let new = String::from_utf8_lossy(new.map_or(&[][..], Vec::as_slice));
        for (_, text) in expected {
            match text.strip_prefix('!') {
                Some(gone) if new.contains(gone) => {
                    return Err(format!("{file:?} still has `{gone}`"));
                }
                None if !new.contains(text) => return Err(format!("{file:?} lacks `{text}`")),
                _ => {}
            }
        }
    }
    if after.endpoints != expect.endpoints {
        return Err(format!(
            "endpoints {:?}, expected {:?}",
            after.endpoints, expect.endpoints
        ));
    }
    if before.endpoints == expect.endpoints && after.endpoint_ids != before.endpoint_ids {
        return Err("an existing endpoint was replaced by another graph object".to_owned());
    }
    Ok(())
}

/// What differs between two snapshots, for failure messages (masked).
fn diff(sb: &Sandbox, before: &Snapshot, after: &Snapshot) -> String {
    let text = |bytes: Option<&Vec<u8>>| bytes.map(|b| sb.mask(&String::from_utf8_lossy(b)));
    let mut out = String::new();
    for file in File::ALL {
        let (a, b) = (file.bytes(before), file.bytes(after));
        if a != b {
            let (a, b) = (text(a), text(b));
            let _ = writeln!(out, "{file:?}:\n  before {a:?}\n  after  {b:?}");
        }
    }
    if before.endpoints != after.endpoints {
        let (a, b) = (&before.endpoints, &after.endpoints);
        let _ = writeln!(out, "endpoints: {a:?} -> {b:?}");
    } else if before.endpoint_ids != after.endpoint_ids {
        let _ = writeln!(
            out,
            "endpoint identities changed:\n  before {:?}\n  after  {:?}",
            before.endpoint_ids, after.endpoint_ids
        );
    }
    out
}

/// An orphan (live endpoints, no config section) that a saved profile or another process
/// uses is not removed, with or without `--if-exists`; once free it is. `run` is the other
/// process's command (none: the profile is the user); `refusal` is the expected exit code
/// and text.
fn busy_orphan(run: &[&str], refusal: (i32, &str)) {
    let mut sb = sandbox();
    let profile = if run.is_empty() {
        VIDEO_PROFILE.replace("output = \"e2e_out\"", "output = \"vm\"")
    } else {
        String::new()
    };
    let (audio, _fake) = crate::video_with(&mut sb, lt_e2e::fake::Script::default(), &profile);
    sb.lt(&["devices", "add-mic", "vm"]).run().expect_code(0);
    // A run refuses orphans, so the other process starts while `vm` is still in the config.
    let mut other = (!run.is_empty()).then(|| {
        let mut lt = sb.lt(run).spawn();
        lt.wait_for_line("waiting for sound", Duration::from_secs(10));
        lt
    });
    forget_device(&sb, "vm");
    let before = sb.snapshot(&audio);
    assert!(before.endpoints.contains(&"vm".to_owned()), "{before:?}");
    for flag in [&[][..], &["--if-exists"]] {
        let args = [&["devices", "remove", "vm"][..], flag].concat();
        let refused = sb.lt(&args).run();
        refused.expect_code(refusal.0);
        assert!(refused.stderr.contains(refusal.1), "{args:?}:\n{refused}");
        if let Some(lt) = &other {
            let pid = lt.pid().to_string();
            assert!(
                refused.stderr.contains(&pid),
                "{args:?}: no pid:\n{refused}"
            );
        }
        assert_eq!(
            sb.snapshot(&audio),
            before,
            "{args:?}: a refusal changed something"
        );
    }
    if let Some(lt) = &mut other {
        lt.interrupt();
        lt.wait(Duration::from_secs(10)).expect_code(0);
    } else {
        sb.lt(&["profiles", "delete", "video"]).run().expect_code(0);
    }
    sb.lt(&["devices", "remove", "vm"]).run().expect_code(0);
    assert!(!sb.snapshot(&audio).endpoints.contains(&"vm".to_owned()));
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn an_orphan_used_by_a_profile_is_not_removed() {
    busy_orphan(&[], (1, "used by profile"));
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn an_orphan_used_by_another_process_is_not_removed() {
    let run = [
        "run",
        "--input",
        "e2e_in",
        "--language",
        "ru",
        "--key",
        "paid",
        "--output",
        "vm_play",
    ];
    busy_orphan(&run, (3, "an ad-hoc run runs in process"));
}
