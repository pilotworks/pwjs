use std::process::{Command, Output};

fn pwjs(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pwjs"))
        .args(args)
        .output()
        .expect("the pwjs binary should start")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn no_arguments_prints_usage() {
    let output = pwjs(&[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("usage:"));
}

#[test]
fn missing_file_is_reported() {
    let output = pwjs(&["does-not-exist.js"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("cannot read does-not-exist.js"));
}

// Replace with a real evaluation test in M1.
#[test]
fn readable_file_reaches_the_engine() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/empty.js");
    let output = pwjs(&[script]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("not implemented"));
}
