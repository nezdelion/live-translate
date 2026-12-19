//! Conflicting and invalid settings.
//!
//! Each case is a user's attempt (a device command, or an edit in `lt config edit`) that
//! the specs say must be rejected. After it: exit code 1, an error naming the conflict, the
//! bytes of `lt`'s files and the graph's endpoints exactly as before, and no draft left
//! behind. The start state and the attempt are the case's fields.

use lt_e2e::{AudioServer, Sandbox};

use crate::sandbox;

struct Case {
    /// What is wrong, for failure messages.
    what: &'static str,
    /// Brings a fresh sandbox to the start state.
    start: fn(&Sandbox, &AudioServer),
    /// The `lt` arguments; `config edit` when an editor is given.
    args: Vec<String>,
    /// The editor script body that edits the draft in `"$1"`.
    editor: Option<String>,
    /// Text of the error on stderr.
    error: &'static str,
}

/// An attempt to run `args` on the start state.
fn command(
    what: &'static str,
    start: fn(&Sandbox, &AudioServer),
    args: &[&str],
    error: &'static str,
) -> Case {
    Case {
        what,
        start,
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        editor: None,
        error,
    }
}

/// An attempt to save the draft the editor script `body` makes.
fn draft(
    what: &'static str,
    start: fn(&Sandbox, &AudioServer),
    body: String,
    error: &'static str,
) -> Case {
    Case {
        what,
        start,
        args: vec!["config".to_owned(), "edit".to_owned()],
        editor: Some(body),
        error,
    }
}

fn nothing(_: &Sandbox, _: &AudioServer) {}

fn add_sink(sb: &Sandbox, id: &str) {
    sb.lt(&["devices", "add-speaker", id]).run().expect_code(0);
}

/// Editor body that appends a profile `p` with the given direction tables to the draft.
fn profile(directions: &[String]) -> String {
    let mut text = String::from("[[profiles]]\nname = \"p\"\n");
    for (i, d) in directions.iter().enumerate() {
        if d.contains("\nid = ") || d.starts_with("id = ") {
            text.push_str(d);
        } else {
            text.push_str(&d.replacen(
                "[[profiles.directions]]\n",
                &format!("[[profiles.directions]]\nid = \"d{i}\"\n"),
                1,
            ));
        }
    }
    format!("cat >> \"$1\" <<'EOF'\n{text}EOF")
}

/// A direction table; `extra` adds lines to it.
fn direction(source: &str, output: Option<&str>, extra: &str) -> String {
    let output = output.map_or_else(String::new, |o| format!("output = \"{o}\"\n"));
    format!(
        "[[profiles.directions]]\ninput = \"{source}\"\ntarget_language = \"ru\"\nkey = \"paid\"\n{output}{extra}\n"
    )
}

/// A direction from `source` to language `target` with `key`.
fn direction_to(source: &str, target: &str, key: &str) -> String {
    format!(
        "[[profiles.directions]]\ninput = \"{source}\"\ntarget_language = \"{target}\"\nkey = \"{key}\"\n"
    )
}

/// One direction with a bad `extra` line.
fn one_direction(extra: &str) -> String {
    profile(&[direction("src", None, extra)])
}

fn runs(cases: &[Case]) {
    let mut problems = Vec::new();
    for case in cases {
        if let Err(problem) = attempt(case) {
            problems.push(format!("{}: {problem}", case.what));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}

fn attempt(case: &Case) -> Result<(), String> {
    let sb = sandbox();
    let audio = AudioServer::start(&sb);
    (case.start)(&sb, &audio);
    let before = sb.snapshot(&audio);
    let args: Vec<&str> = case.args.iter().map(String::as_str).collect();
    let mut cmd = sb.lt(&args);
    if let Some(body) = &case.editor {
        cmd = cmd.env("EDITOR", &sb.editor(body).display().to_string());
    }
    let done = cmd.run();
    let after = sb.snapshot(&audio);
    let problem = if done.code != Some(1) {
        Some(format!("exit code {:?}, expected 1", done.code))
    } else if !done.stderr.contains(case.error) {
        Some(format!("no `{}` on stderr", case.error))
    } else if before != after {
        Some("files or graph changed".to_owned())
    } else if sb.lt_files().iter().any(|p| p.starts_with(sb.path("tmp"))) {
        Some("a draft was left behind".to_owned())
    } else {
        None
    };
    problem.map_or(Ok(()), |p| Err(sb.mask(&format!("{p}\n{done}"))))
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn device_conflicts_are_rejected() {
    let long_id = "x".repeat(49);
    let long_description = "d".repeat(65);
    let mut cases = vec![
        command(
            "foreign sink with the name of a new sink",
            |_, audio| {
                audio.load_null_sink("e2e_in");
            },
            &["devices", "add-speaker", "e2e_in"],
            "`e2e_in`",
        ),
        command(
            "foreign sink as the backing sink of a microphone",
            |_, audio| {
                audio.load_null_sink("call_play");
            },
            &["devices", "add-mic", "call"],
            "`call_play`",
        ),
        command(
            "managed sink as the backing sink of a microphone",
            |sb, _| add_sink(sb, "vm_play"),
            &["devices", "add-mic", "vm"],
            "`vm_play`",
        ),
        command(
            "managed sink with the name of a microphone",
            |sb, _| add_sink(sb, "vm"),
            &["devices", "add-mic", "vm"],
            "`vm`",
        ),
    ];
    for id in ["", "a b", long_id.as_str(), "тест", "a/b"] {
        cases.push(command(
            "invalid id",
            nothing,
            &["devices", "add-speaker", id],
            "id must be 1-48",
        ));
    }
    for description in [
        "say \"hi\"",
        "it's",
        "back\\slash",
        "",
        long_description.as_str(),
    ] {
        cases.push(command(
            "invalid description",
            nothing,
            &[
                "devices",
                "add-speaker",
                "e2e_in",
                "--description",
                description,
            ],
            "description must be 1-64",
        ));
    }
    runs(&cases);
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn profile_conflicts_are_rejected() {
    let cases = [
        draft(
            "the same source twice",
            nothing,
            profile(&[
                direction("src", None, ""),
                direction("src", None, ""),
            ]),
            "a source can feed only one direction",
        ),
        draft(
            "a direction playing into its own source",
            nothing,
            profile(&[direction("loop_in", Some("loop_in"), "")]),
            "feedback loop",
        ),
        draft(
            "a sink monitor named as the source",
            nothing,
            profile(&[direction("loop_in.monitor", None, "")]),
            "use the sink name `loop_in`, not its monitor",
        ),
        draft(
            "one direction capturing the virtual microphone the other plays into",
            |sb, _| {
                sb.lt(&["devices", "add-mic", "vmic"]).run().expect_code(0);
            },
            profile(&[
                direction("src", Some("vmic"), ""),
                direction("vmic", None, ""),
            ]),
            "feedback loop",
        ),
        draft(
            "an unknown key",
            nothing,
            profile(&[direction_to("src", "ru", "nokey")]),
            "unknown key `nokey`",
        ),
        draft(
            "an unsupported language",
            nothing,
            profile(&[direction_to("src", "zz", "paid")]),
            "`zz` is not supported",
        ),
        draft(
            "duplicate direction id",
            nothing,
            "cat >> \"$1\" <<'EOF'\n[[profiles]]\nname = \"p\"\n[[profiles.directions]]\nid = \"tv\"\ninput = \"a\"\ntarget_language = \"ru\"\nkey = \"paid\"\n[[profiles.directions]]\nid = \"tv\"\ninput = \"b\"\ntarget_language = \"en\"\nkey = \"paid\"\nEOF"
                .to_owned(),
            "duplicate direction id `tv`",
        ),
        draft(
            "direction without id",
            nothing,
            "cat >> \"$1\" <<'EOF'\n[[profiles]]\nname = \"p\"\n[[profiles.directions]]\ninput = \"a\"\ntarget_language = \"ru\"\nkey = \"paid\"\nEOF"
                .to_owned(),
            "missing field `id`",
        ),
        draft(
            "a draft that adds a device",
            nothing,
            "cat >> \"$1\" <<'EOF'\n[[devices]]\nid = \"new\"\nkind = \"speaker\"\ndescription = \"new\"\npersist = false\nEOF"
                .to_owned(),
            "devices cannot change through a draft",
        ),
        draft(
            "a draft that removes a device",
            |sb, _| add_sink(sb, "e2e_in"),
            "sed -i '/^\\[\\[devices\\]\\]$/,$d' \"$1\"".to_owned(),
            "devices cannot change through a draft",
        ),
    ];
    runs(&cases);
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn invalid_numbers_and_endpoints_are_rejected() {
    // (setting in the direction, text of the error)
    let numbers = [
        (
            "playback_speed = 9.0",
            "`playback_speed` must be a number from 0.5 to 3",
        ),
        (
            "playback_speed = 0.1",
            "`playback_speed` must be a number from 0.5 to 3",
        ),
        (
            "playback_speed = nan",
            "`playback_speed` must be a number from 0.5 to 3",
        ),
        (
            "silence_threshold_db = 5.0",
            "`silence_threshold_db` must be a number from -90 to 0",
        ),
        (
            "silence_threshold_db = -100.0",
            "`silence_threshold_db` must be a number from -90 to 0",
        ),
        (
            "silence_threshold_db = nan",
            "`silence_threshold_db` must be a number from -90 to 0",
        ),
        (
            "close_after_silence_s = 5.0",
            "`close_after_silence_s` must be a number from 10 to 110",
        ),
        (
            "close_after_silence_s = 200.0",
            "`close_after_silence_s` must be a number from 10 to 110",
        ),
        (
            "close_after_silence_s = nan",
            "`close_after_silence_s` must be a number from 10 to 110",
        ),
    ];
    let mut cases: Vec<Case> = numbers
        .into_iter()
        .map(|(setting, error)| draft(setting, nothing, one_direction(setting), error))
        .collect();
    for (setting, field) in [
        ("price_input_per_min = -1.0", "price_input_per_min"),
        ("price_output_per_min = nan", "price_output_per_min"),
    ] {
        cases.push(draft(
            setting,
            nothing,
            format!("sed -i 's|^{field} = .*|{setting}|' \"$1\""),
            match field {
                "price_input_per_min" => "`price_input_per_min` must be a number >= 0",
                _ => "`price_output_per_min` must be a number >= 0",
            },
        ));
    }
    for endpoint in ["ws://example.com/ws", "ws://192.0.2.1/ws"] {
        cases.push(draft(
            endpoint,
            nothing,
            format!(
                "sed -i -e '/^\\[providers.gemini\\]$/,/^\\[/{{/^session_endpoint = /d}}' \
                 -e 's|^\\[providers.gemini\\]$|&\\nsession_endpoint = \"{endpoint}\"|' \"$1\""
            ),
            "`ws://` is allowed only for localhost",
        ));
    }
    runs(&cases);
}
