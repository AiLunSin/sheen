//! Contract snapshot: the public `sheen` surface may only grow, never shrink.
//!
//! These exercise the real binary (via `CARGO_BIN_EXE_sheen`) and assert that
//! every command and exit code the contract publishes is still present. Removing
//! or renaming one fails the test — which is the point: it is the guard between
//! "we changed the interface" and "we silently broke callers".

use std::process::Command;

use serde_json::Value;

/// Run the built binary with `args`, returning `(exit_code, parsed_stdout_json)`.
fn run(args: &[&str]) -> (i32, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_sheen"))
        .args(args)
        .output()
        .expect("the sheen binary should run");
    let code = output.status.code().unwrap_or(-1);
    let json = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    (code, json)
}

#[test]
fn schema_commands_are_only_added_never_removed() {
    let (code, schema) = run(&["schema"]);
    assert_eq!(code, 0, "`sheen schema` should exit 0");

    let names: Vec<&str> = schema["commands"]
        .as_array()
        .expect("schema.commands is an array")
        .iter()
        .filter_map(|command| command["name"].as_str())
        .collect();

    for required in [
        "schema", "list", "new", "install", "check", "plan", "preview", "run", "bench", "pack",
    ] {
        assert!(
            names.contains(&required),
            "contract command `{required}` is missing from `sheen schema`"
        );
    }
}

#[test]
fn published_exit_codes_are_stable() {
    let (_, schema) = run(&["schema"]);
    let exits = schema["exit_codes"]
        .as_object()
        .expect("schema.exit_codes is an object");
    for code in ["0", "1", "2", "3", "4"] {
        assert!(
            exits.contains_key(code),
            "documented exit code {code} is missing from the contract"
        );
    }
}

#[test]
fn list_json_keeps_its_shape() {
    let (code, value) = run(&["list", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(value["ok"], Value::Bool(true));
    assert!(
        value["effects"]
            .as_array()
            .is_some_and(|effects| !effects.is_empty()),
        "`list --json` should report a non-empty `effects` array"
    );
}
