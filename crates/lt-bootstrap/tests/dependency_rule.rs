//! Enforces the layering rule of the workspace over `cargo metadata`.

use std::collections::BTreeMap;
use std::process::Command;

use serde_json::Value;

/// Workspace crates each crate may depend on (normal and build dependencies).
const ALLOWED: &[(&str, &[&str])] = &[
    ("lt-core", &[]),
    ("lt-dsp", &["lt-core"]),
    ("lt-gemini", &["lt-core"]),
    ("lt-platform", &["lt-core"]),
    ("lt-secrets", &["lt-core"]),
    ("lt-engine", &["lt-core"]),
    (
        "lt-bootstrap",
        &[
            "lt-core",
            "lt-dsp",
            "lt-gemini",
            "lt-platform",
            "lt-secrets",
            "lt-engine",
        ],
    ),
    ("lt-cli", &["lt-engine", "lt-bootstrap"]),
    ("lt-ui-slint", &["lt-engine", "lt-bootstrap"]),
    // Test fakes; only ever a dev-dependency.
    ("lt-testkit", &["lt-core", "lt-platform"]),
    // End-to-end harness; see DEV_ONLY.
    ("lt-e2e", &[]),
];

/// Workspace crates allowed only as dev-dependencies: no normal or build edge may lead to
/// them, whatever `ALLOWED` says.
const DEV_ONLY: &[&str] = &["lt-e2e"];

/// External crates the pure core may use: no I/O, no runtime, no platform bindings.
const CORE_EXTERNAL: &[&str] = &[
    "async-trait",
    "indexmap",
    "serde",
    "sha2",
    "subtle",
    "thiserror",
    "url",
];

#[test]
fn workspace_follows_dependency_rule() {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo metadata runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: Value = serde_json::from_slice(&output.stdout).expect("metadata is JSON");

    let mut deps: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for package in metadata["packages"].as_array().expect("packages") {
        let name = package["name"].as_str().expect("name").to_owned();
        let list = package["dependencies"]
            .as_array()
            .expect("dependencies")
            .iter()
            .filter(|d| d["kind"].as_str() != Some("dev"))
            .map(|d| d["name"].as_str().expect("dependency name").to_owned())
            .collect();
        deps.insert(name, list);
    }

    let allowed: BTreeMap<&str, &[&str]> = ALLOWED.iter().copied().collect();
    let mut violations = Vec::new();
    for (name, list) in &deps {
        let Some(ours) = allowed.get(name.as_str()) else {
            violations.push(format!("{name} is not covered by the dependency rule"));
            continue;
        };
        for dep in list {
            if DEV_ONLY.contains(&dep.as_str()) {
                violations.push(format!("{name} may use {dep} only as a dev-dependency"));
                continue;
            }
            let internal = allowed.contains_key(dep.as_str());
            let forbidden = if internal {
                !ours.contains(&dep.as_str())
            } else {
                name == "lt-core" && !CORE_EXTERNAL.contains(&dep.as_str())
            };
            if forbidden {
                violations.push(format!("{name} must not depend on {dep}"));
            }
        }
    }
    assert!(violations.is_empty(), "{violations:#?}");
}
